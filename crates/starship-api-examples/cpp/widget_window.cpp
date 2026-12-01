#include "widget_window.hpp"
#include "widget_bridge.h"

#include <QByteArray>
#include <QCoreApplication>
#include <QGuiApplication>
#include <QMetaObject>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QTimer>
#include <QUrl>

#include <cstdlib>
#include <mutex>

struct WidgetModelHandle {
    std::mutex mu;
    bool alive = true;
    WidgetModel *model = nullptr;
    WidgetViewData pending;
    bool hasPending = false;
    bool quitRequested = false;
};

WidgetModel::WidgetModel(QObject *parent) : QObject(parent) {}

void WidgetModel::apply(WidgetViewData next) {
    m_data = std::move(next);
    emit changed();
}

static const char kWidgetQml[] = R"QML(
import QtQuick

Window {
    visible: true
    width: 720
    height: 480
    title: "Starship Cluster Widget"
    flags: Qt.Window | Qt.FramelessWindowHint
    color: "#0e1722"

    Rectangle {
        anchors.fill: parent
        anchors.margins: 18
        radius: 16
        color: "#141f2d"
        border.color: widgetModel.accentColor
        border.width: 2

        Rectangle {
            id: topBar
            anchors.top: parent.top
            anchors.left: parent.left
            anchors.right: parent.right
            height: 48
            radius: 14
            color: "#192738"

            Row {
                anchors.left: parent.left
                anchors.leftMargin: 16
                anchors.verticalCenter: parent.verticalCenter
                spacing: 10

                Rectangle {
                    width: 10
                    height: 10
                    radius: 5
                    anchors.verticalCenter: parent.verticalCenter
                    color: widgetModel.accentColor
                }
                Text {
                    text: widgetModel.title
                    color: "#e7edf4"
                    font.pixelSize: 16
                    font.bold: true
                    anchors.verticalCenter: parent.verticalCenter
                }
            }

            Rectangle {
                anchors.right: parent.right
                anchors.rightMargin: 14
                anchors.verticalCenter: parent.verticalCenter
                height: 26
                width: hbLabel.implicitWidth + 18
                radius: 13
                color: "#102838"
                border.color: widgetModel.accentColor
                border.width: 1

                Text {
                    id: hbLabel
                    anchors.centerIn: parent
                    text: "SANDBOX · HB #" + widgetModel.heartbeatSeq
                    color: widgetModel.accentColor
                    font.pixelSize: 12
                    font.bold: true
                }
            }
        }

        Column {
            anchors.centerIn: parent
            width: Math.max(0, parent.width - 64)
            spacing: 14

            Rectangle {
                anchors.horizontalCenter: parent.horizontalCenter
                width: 96
                height: 96
                radius: 48
                color: "#1b2a3c"
                border.color: widgetModel.accentColor
                border.width: 2

                Text {
                    anchors.centerIn: parent
                    text: widgetModel.arrow
                    color: widgetModel.accentColor
                    font.pixelSize: 48
                    font.bold: true
                }
            }

            Text {
                width: parent.width
                text: widgetModel.distanceText
                color: "#ffffff"
                font.pixelSize: 40
                font.bold: true
                horizontalAlignment: Text.AlignHCenter
                elide: Text.ElideRight
            }

            Text {
                width: parent.width
                text: widgetModel.maneuver
                color: "#d4e2f0"
                font.pixelSize: 24
                font.bold: true
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }

            Text {
                width: parent.width
                text: widgetModel.subtitle
                color: "#93a8be"
                font.pixelSize: 15
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.WordWrap
            }
        }

        Rectangle {
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            anchors.right: parent.right
            height: 44
            color: "#111a26"
            radius: 12

            Row {
                anchors.centerIn: parent
                spacing: 18

                Text {
                    text: "NavData #" + widgetModel.navSeq
                    color: "#a8b7c6"
                    font.pixelSize: 13
                }
                Text {
                    text: "·"
                    color: "#4a6178"
                    font.pixelSize: 13
                }
                Text {
                    text: "Assets: " + widgetModel.assetChunks + " (" + widgetModel.assetBytes + " B)"
                    color: "#a8b7c6"
                    font.pixelSize: 13
                }
                Text {
                    text: "·"
                    color: "#4a6178"
                    font.pixelSize: 13
                }
                Text {
                    text: widgetModel.statusText
                    color: widgetModel.accentColor
                    font.pixelSize: 13
                    font.bold: true
                }
            }
        }
    }
}
)QML";

extern "C" WidgetModelHandle *widget_model_create(void) {
    return new WidgetModelHandle();
}

extern "C" bool widget_model_update(
    WidgetModelHandle *handle,
    const char *title,
    const char *subtitle,
    const char *maneuver,
    const char *arrow,
    const char *distance_text,
    const char *accent_color,
    const char *status_text,
    unsigned long long nav_seq,
    unsigned long long heartbeat_seq,
    unsigned long long asset_chunks,
    unsigned long long asset_bytes
) {
    if (!handle) {
        return false;
    }

    WidgetViewData next;
    next.title = QString::fromUtf8(title ? title : "");
    next.subtitle = QString::fromUtf8(subtitle ? subtitle : "");
    next.maneuver = QString::fromUtf8(maneuver ? maneuver : "");
    next.arrow = QString::fromUtf8(arrow ? arrow : "↑");
    next.distanceText = QString::fromUtf8(distance_text ? distance_text : "");
    next.accentColor = QString::fromUtf8(accent_color ? accent_color : "#38bdf8");
    next.statusText = QString::fromUtf8(status_text ? status_text : "");
    next.navSeq = nav_seq;
    next.heartbeatSeq = heartbeat_seq;
    next.assetChunks = asset_chunks;
    next.assetBytes = asset_bytes;

    std::lock_guard<std::mutex> lock(handle->mu);
    if (!handle->alive) {
        return false;
    }
    if (!handle->model) {
        handle->pending = std::move(next);
        handle->hasPending = true;
        return true;
    }

    WidgetModel *model = handle->model;
    return QMetaObject::invokeMethod(
        model,
        [model, data = std::move(next)]() mutable {
            model->apply(std::move(data));
        },
        Qt::QueuedConnection
    );
}

extern "C" void widget_request_quit(WidgetModelHandle *handle) {
    if (!handle) {
        return;
    }
    std::lock_guard<std::mutex> lock(handle->mu);
    handle->quitRequested = true;
    if (handle->model) {
        QMetaObject::invokeMethod(
            QCoreApplication::instance(),
            []() { QCoreApplication::quit(); },
            Qt::QueuedConnection
        );
    }
}

extern "C" int widget_run_qt(
    int argc,
    char **argv,
    WidgetModelHandle *handle,
    WidgetReadyCallback on_ready,
    void *ready_ctx
) {
    setenv("QT_QPA_PLATFORM", "wayland", 1);
    setenv("QT_WAYLAND_DISABLE_WINDOWDECORATION", "1", 1);

    QGuiApplication app(argc, argv);
    WidgetModel model;

    bool quit_now = false;
    {
        std::lock_guard<std::mutex> lock(handle->mu);
        if (handle->hasPending) {
            model.apply(std::move(handle->pending));
            handle->hasPending = false;
        }
        handle->model = &model;
        quit_now = handle->quitRequested;
    }

    QQmlApplicationEngine engine;
    engine.rootContext()->setContextProperty(QStringLiteral("widgetModel"), &model);
    engine.loadData(
        QByteArray(kWidgetQml, static_cast<qsizetype>(sizeof(kWidgetQml) - 1)),
        QUrl(QStringLiteral("qrc:/starship/example_widget.qml"))
    );

    int rc = 1;
    if (!engine.rootObjects().isEmpty() && !quit_now) {
        if (on_ready) {
            QTimer::singleShot(0, &app, [on_ready, ready_ctx]() {
                on_ready(ready_ctx);
            });
        }
        rc = app.exec();
    }

    {
        std::lock_guard<std::mutex> lock(handle->mu);
        handle->model = nullptr;
        handle->alive = false;
    }
    return rc;
}

extern "C" void widget_model_destroy(WidgetModelHandle *handle) {
    delete handle;
}
