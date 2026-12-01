#include "cluster_model.hpp"
#include "shell_bridge.h"

#include <QByteArray>
#include <QGuiApplication>
#include <QMetaObject>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QUrl>

#include <mutex>

struct ClusterModelHandle {
    std::mutex mu;
    bool alive = true;
    ClusterModel *model = nullptr;
    ClusterSnapshotData pending;
    bool hasPending = false;
};

ClusterModel::ClusterModel(QObject *parent) : QObject(parent) {}

void ClusterModel::apply(ClusterSnapshotData next) {
    m_data = std::move(next);
    emit changed();
}

static const char kClusterQml[] = R"QML(
import QtQuick

Window {
    visible: true
    width: 800
    height: 420
    title: "Cluster"
    flags: Qt.Window | Qt.FramelessWindowHint
    // Center 60% remains transparent so ephemeral ClusterWidget surfaces render underneath trusted UI.
    color: "transparent"

    // Left trusted cluster rail (20% width)
    Rectangle {
        id: leftRail
        anchors.top: parent.top
        anchors.bottom: parent.bottom
        anchors.left: parent.left
        width: Math.round(parent.width * 0.20)
        color: "#111922"

        Rectangle {
            anchors.top: parent.top
            anchors.bottom: parent.bottom
            anchors.right: parent.right
            width: 1
            color: "#223244"
        }

        Column {
            anchors.centerIn: parent
            width: Math.max(0, parent.width - 24)
            spacing: 14

            Text {
                width: parent.width
                text: clusterModel.feedStatus
                color: "#a8b7c6"
                font.pixelSize: 13
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }
            Text {
                width: parent.width
                text: clusterModel.speed
                color: "#e7edf4"
                font.pixelSize: 34
                font.bold: true
                horizontalAlignment: Text.AlignHCenter
                elide: Text.ElideRight
            }
            Text {
                width: parent.width
                text: clusterModel.rpm
                color: "#a8b7c6"
                font.pixelSize: 18
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }
        }
    }

    // Center trusted frame hairline around the 60% ClusterWidget viewport
    Rectangle {
        anchors.top: parent.top
        anchors.bottom: parent.bottom
        anchors.left: leftRail.right
        anchors.right: rightRail.left
        color: "transparent"
        border.color: "#1d2a38"
        border.width: 1
    }

    // Right trusted cluster rail (20% width)
    Rectangle {
        id: rightRail
        anchors.top: parent.top
        anchors.bottom: parent.bottom
        anchors.right: parent.right
        width: Math.round(parent.width * 0.20)
        color: "#111922"

        Rectangle {
            anchors.top: parent.top
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            width: 1
            color: "#223244"
        }

        Column {
            anchors.centerIn: parent
            width: Math.max(0, parent.width - 24)
            spacing: 12

            Text {
                width: parent.width
                text: clusterModel.door
                color: clusterModel.doorOpen ? "#ffb86e" : "#e7edf4"
                font.pixelSize: 16
                font.bold: true
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }
            Text {
                width: parent.width
                text: clusterModel.driverLock
                color: "#e7edf4"
                font.pixelSize: 15
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }
            Rectangle {
                width: parent.width
                height: 1
                color: "#223244"
            }
            Text {
                width: parent.width
                text: clusterModel.adapter
                color: "#e7edf4"
                font.pixelSize: 16
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }
            Text {
                width: parent.width
                text: clusterModel.details
                color: "#a8b7c6"
                font.pixelSize: 12
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }
            Text {
                width: parent.width
                text: clusterModel.capabilities
                color: "#7f93a8"
                font.pixelSize: 11
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }
        }
    }
}
)QML";

extern "C" ClusterModelHandle *cluster_model_create(void) {
    return new ClusterModelHandle();
}

extern "C" bool cluster_model_update(
    ClusterModelHandle *handle,
    const char *feed_status,
    const char *adapter,
    const char *details,
    const char *capabilities,
    const char *speed,
    const char *door,
    bool door_open,
    const char *rpm,
    const char *driver_lock
) {
    if (!handle) {
        return false;
    }

    ClusterSnapshotData next;
    next.feedStatus = QString::fromUtf8(feed_status ? feed_status : "");
    next.adapter = QString::fromUtf8(adapter ? adapter : "");
    next.details = QString::fromUtf8(details ? details : "");
    next.capabilities = QString::fromUtf8(capabilities ? capabilities : "");
    next.speed = QString::fromUtf8(speed ? speed : "");
    next.door = QString::fromUtf8(door ? door : "");
    next.doorOpen = door_open;
    next.rpm = QString::fromUtf8(rpm ? rpm : "");
    next.driverLock = QString::fromUtf8(driver_lock ? driver_lock : "");

    std::lock_guard<std::mutex> lock(handle->mu);
    if (!handle->alive) {
        return false;
    }
    if (!handle->model) {
        handle->pending = std::move(next);
        handle->hasPending = true;
        return true;
    }

    ClusterModel *model = handle->model;
    return QMetaObject::invokeMethod(
        model,
        [model, data = std::move(next)]() mutable {
            model->apply(std::move(data));
        },
        Qt::QueuedConnection
    );
}

extern "C" int cluster_run_qt(int argc, char **argv, ClusterModelHandle *handle) {
    QGuiApplication app(argc, argv);
    ClusterModel model;

    {
        std::lock_guard<std::mutex> lock(handle->mu);
        if (handle->hasPending) {
            model.apply(std::move(handle->pending));
            handle->hasPending = false;
        }
        handle->model = &model;
    }

    QQmlApplicationEngine engine;
    engine.rootContext()->setContextProperty(QStringLiteral("clusterModel"), &model);
    engine.loadData(
        QByteArray(kClusterQml, static_cast<qsizetype>(sizeof(kClusterQml) - 1)),
        QUrl(QStringLiteral("qrc:/starship/cluster.qml"))
    );

    int rc = 1;
    if (!engine.rootObjects().isEmpty()) {
        rc = app.exec();
    }

    {
        std::lock_guard<std::mutex> lock(handle->mu);
        handle->model = nullptr;
        handle->alive = false;
    }
    return rc;
}

extern "C" void cluster_model_destroy(ClusterModelHandle *handle) {
    delete handle;
}
