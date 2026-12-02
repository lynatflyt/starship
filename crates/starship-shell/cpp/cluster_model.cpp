#include "cluster_model.hpp"
#include "shell_bridge.h"

#include <QByteArray>
#include <QFont>
#include <QFontDatabase>
#include <QGuiApplication>
#include <QMetaObject>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QStringList>
#include <QUrl>

#include <mutex>

struct ClusterModelHandle {
    std::mutex mu;
    bool alive = true;
    ClusterModel *model = nullptr;
    ClusterSnapshotData pending;
    bool hasPending = false;
    bool pendingWidgetActive = false;
};

ClusterModel::ClusterModel(QObject *parent) : QObject(parent) {}

void ClusterModel::apply(ClusterSnapshotData next) {
    m_data = std::move(next);
    emit changed();
}

void ClusterModel::setWidgetActive(bool active) {
    if (m_widgetActive == active) {
        return;
    }
    m_widgetActive = active;
    emit widgetActiveChanged();
}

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
    double speed_kmh,
    bool speed_valid,
    bool speed_stale,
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
    next.speedKmh = speed_kmh;
    next.speedValid = speed_valid;
    next.speedStale = speed_stale;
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

extern "C" bool cluster_model_set_widget_active(ClusterModelHandle *handle, bool active) {
    if (!handle) {
        return false;
    }

    std::lock_guard<std::mutex> lock(handle->mu);
    if (!handle->alive) {
        return false;
    }
    if (!handle->model) {
        handle->pendingWidgetActive = active;
        return true;
    }

    ClusterModel *model = handle->model;
    return QMetaObject::invokeMethod(
        model,
        [model, active]() {
            model->setWidgetActive(active);
        },
        Qt::QueuedConnection
    );
}

extern "C" int cluster_run_qt(
    int argc,
    char **argv,
    ClusterModelHandle *handle,
    const unsigned char *qml_data,
    size_t qml_len,
    const unsigned char *font_data,
    size_t font_len
) {
    if (!handle || !qml_data || qml_len == 0) {
        return 1;
    }

    QGuiApplication app(argc, argv);

    QString alloFamily = QStringLiteral("Allo Variable");
    if (font_data && font_len > 0) {
        QByteArray bytes = QByteArray::fromRawData(
            reinterpret_cast<const char *>(font_data),
            static_cast<qsizetype>(font_len)
        );
        int fontId = QFontDatabase::addApplicationFontFromData(bytes);
        if (fontId >= 0) {
            const QStringList families = QFontDatabase::applicationFontFamilies(fontId);
            if (!families.isEmpty()) {
                alloFamily = families.first();
            }
        }
    }
    app.setFont(QFont(alloFamily));

    ClusterModel model;

    {
        std::lock_guard<std::mutex> lock(handle->mu);
        if (handle->hasPending) {
            model.apply(std::move(handle->pending));
            handle->hasPending = false;
        }
        model.setWidgetActive(handle->pendingWidgetActive);
        handle->model = &model;
    }

    QQmlApplicationEngine engine;
    engine.rootContext()->setContextProperty(QStringLiteral("clusterModel"), &model);
    engine.rootContext()->setContextProperty(QStringLiteral("alloFontFamily"), alloFamily);
    QByteArray qmlBytes = QByteArray::fromRawData(
        reinterpret_cast<const char *>(qml_data),
        static_cast<qsizetype>(qml_len)
    );
    engine.loadData(qmlBytes, QUrl(QStringLiteral("qrc:/starship/cluster.qml")));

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
