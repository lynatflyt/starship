#include "examples_window.hpp"
#include "examples_bridge.h"

#include <QBuffer>
#include <QFile>
#include <QFileInfo>
#include <QFileSystemWatcher>
#include <QGuiApplication>
#include <QImage>
#include <QJsonDocument>
#include <QJsonObject>
#include <QMetaObject>
#include <QQmlApplicationEngine>
#include <QQmlComponent>
#include <QQmlContext>
#include <QQmlError>
#include <QQuickItem>
#include <QStringList>
#include <QUrl>

#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <thread>

struct ExamplesModel::DispatchShared {
    std::mutex mu;
    std::condition_variable cv;
    bool alive = true;
    size_t inflight = 0;
    ExamplesModel *model = nullptr;
};

ExamplesModel::ExamplesModel(void *ctx, QObject *parent)
    : QObject(parent),
      m_ctx(ctx),
      m_dispatch(std::make_shared<DispatchShared>()),
      m_timer(new QTimer(this)) {
    m_dispatch->model = this;
    connect(m_timer, &QTimer::timeout, this, &ExamplesModel::pollSnapshot);
    pollSnapshot();
    m_timer->start(120);
}

ExamplesModel::~ExamplesModel() {
    if (m_dispatch) {
        std::unique_lock<std::mutex> lock(m_dispatch->mu);
        m_dispatch->alive = false;
        m_dispatch->model = nullptr;
        m_dispatch->cv.wait(lock, [this]() { return m_dispatch->inflight == 0; });
    }
}

void ExamplesModel::setActivePage(const QString &page) {
    if (m_activePage == page) {
        return;
    }
    m_activePage = page;
    emit activePageChanged();
}

void ExamplesModel::setQmlError(const QString &err) {
    if (m_qmlError == err) {
        return;
    }
    m_qmlError = err;
    emit qmlErrorChanged();
}

void ExamplesModel::clearError() {
    if (!m_lastError.isEmpty()) {
        m_lastError.clear();
        emit lastErrorChanged();
    }
}

void ExamplesModel::pollSnapshot() {
    char *raw = examples_poll_snapshot_json(m_ctx);
    if (!raw) {
        return;
    }
    QByteArray bytes(raw);
    examples_free_string(raw);
    if (bytes == m_lastJson) {
        return;
    }
    QJsonParseError err;
    QJsonDocument doc = QJsonDocument::fromJson(bytes, &err);
    if (err.error != QJsonParseError::NoError || !doc.isObject()) {
        return;
    }
    m_lastJson = std::move(bytes);
    m_snapshot = doc.object().toVariantMap();
    emit snapshotChanged();
}

void ExamplesModel::finishDispatch(bool ok, const QString &errText) {
    if (!ok) {
        if (m_lastError != errText) {
            m_lastError = errText;
            emit lastErrorChanged();
        }
    } else if (!m_lastError.isEmpty()) {
        m_lastError.clear();
        emit lastErrorChanged();
    }
    pollSnapshot();
}

bool ExamplesModel::dispatch(const QVariantMap &command) {
    if (!m_ctx || !m_dispatch) {
        return false;
    }
    QJsonObject obj = QJsonObject::fromVariantMap(command);
    QByteArray payload = QJsonDocument(obj).toJson(QJsonDocument::Compact);

    auto shared = m_dispatch;
    {
        std::lock_guard<std::mutex> lock(shared->mu);
        if (!shared->alive) {
            return false;
        }
        shared->inflight += 1;
    }

    void *ctx = m_ctx;
    std::thread([shared, ctx, payload = std::move(payload)]() {
        char *errPtr = nullptr;
        bool ok = examples_send_command_json(ctx, payload.constData(), &errPtr);
        QString errText;
        if (!ok) {
            errText = errPtr ? QString::fromUtf8(errPtr) : QStringLiteral("Command failed");
        }
        if (errPtr) {
            examples_free_string(errPtr);
        }

        {
            std::lock_guard<std::mutex> lock(shared->mu);
            if (shared->alive && shared->model) {
                ExamplesModel *model = shared->model;
                QMetaObject::invokeMethod(
                    model,
                    [model, ok, errText]() { model->finishDispatch(ok, errText); },
                    Qt::QueuedConnection
                );
            }
            shared->inflight -= 1;
        }
        shared->cv.notify_all();
    }).detach();

    return true;
}

static const char kHostWindowQml[] = R"QML(
import QtQuick

Window {
    id: hostWindow
    visible: true
    width: 1280
    height: 480
    title: "Starship API Examples"
    flags: Qt.Window | Qt.FramelessWindowHint
    color: "#0e151d"

    Item {
        id: contentHost
        objectName: "contentHost"
        anchors.fill: parent
    }

    Rectangle {
        id: qmlErrorBanner
        visible: examplesModel.qmlError.length > 0
        anchors.top: parent.top
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.margins: 12
        height: Math.min(200, qmlErrorText.implicitHeight + 20)
        radius: 8
        color: "#7f1d1d"
        border.color: "#f87171"
        border.width: 1
        z: 999
        clip: true

        Text {
            id: qmlErrorText
            anchors.fill: parent
            anchors.margins: 10
            text: "QML Hot-Reload Error (keeping previous view):\n" + examplesModel.qmlError
            color: "#fee2e2"
            font.pixelSize: 12
            wrapMode: Text.Wrap
        }
    }
}
)QML";

static QString formatComponentErrors(const QQmlComponent &comp) {
    QStringList lines;
    const QList<QQmlError> errors = comp.errors();
    for (const QQmlError &err : errors) {
        lines.append(err.toString());
    }
    if (lines.isEmpty()) {
        return comp.errorString();
    }
    return lines.join(QStringLiteral("\n"));
}

static QByteArray readFileBytes(const QString &path) {
    QFile file(path);
    if (!file.open(QIODevice::ReadOnly)) {
        return QByteArray();
    }
    return file.readAll();
}

extern "C" int examples_run_qt(
    int argc,
    char **argv,
    void *ctx,
    const char *fallback_qml,
    size_t fallback_qml_len
) {
    QGuiApplication app(argc, argv);
    ExamplesModel model(ctx);

    QQmlApplicationEngine engine;
    engine.rootContext()->setContextProperty(QStringLiteral("examplesModel"), &model);
    engine.loadData(
        QByteArray(kHostWindowQml, static_cast<qsizetype>(sizeof(kHostWindowQml) - 1)),
        QUrl(QStringLiteral("qrc:/starship/host.qml"))
    );

    if (engine.rootObjects().isEmpty()) {
        return 1;
    }

    QObject *rootWindow = engine.rootObjects().first();
    auto *contentHost = rootWindow->findChild<QQuickItem *>(QStringLiteral("contentHost"));
    if (!contentHost) {
        return 1;
    }

    QQuickItem *currentItem = nullptr;
    QQmlComponent *currentComp = nullptr;

    auto loadContent = [&](const QByteArray &bytes, const QUrl &baseUrl) -> bool {
        engine.clearComponentCache();
        auto *comp = new QQmlComponent(&engine);
        comp->setData(bytes, baseUrl);
        if (comp->isError()) {
            const QString err = formatComponentErrors(*comp);
            std::fprintf(stderr, "[qml-hot-reload] error:\n%s\n", err.toUtf8().constData());
            model.setQmlError(err);
            comp->deleteLater();
            return false;
        }
        QObject *created = comp->create(engine.rootContext());
        if (!created) {
            const QString err = formatComponentErrors(*comp);
            std::fprintf(stderr, "[qml-hot-reload] create error:\n%s\n", err.toUtf8().constData());
            model.setQmlError(err);
            comp->deleteLater();
            return false;
        }
        auto *newItem = qobject_cast<QQuickItem *>(created);
        if (!newItem) {
            const QString err = QStringLiteral("Root QML object must inherit Item");
            std::fprintf(stderr, "[qml-hot-reload] %s\n", err.toUtf8().constData());
            model.setQmlError(err);
            created->deleteLater();
            comp->deleteLater();
            return false;
        }

        newItem->setParentItem(contentHost);
        newItem->setWidth(contentHost->width());
        newItem->setHeight(contentHost->height());
        QObject::connect(contentHost, &QQuickItem::widthChanged, newItem, [contentHost, newItem]() {
            newItem->setWidth(contentHost->width());
        });
        QObject::connect(contentHost, &QQuickItem::heightChanged, newItem, [contentHost, newItem]() {
            newItem->setHeight(contentHost->height());
        });

        if (currentItem) {
            currentItem->setVisible(false);
            currentItem->setParentItem(nullptr);
            currentItem->deleteLater();
        }
        if (currentComp) {
            currentComp->deleteLater();
        }
        currentItem = newItem;
        currentComp = comp;
        model.setQmlError(QString());
        return true;
    };

    const QByteArray fallbackBytes = (fallback_qml && fallback_qml_len > 0)
        ? QByteArray::fromRawData(fallback_qml, static_cast<qsizetype>(fallback_qml_len))
        : QByteArray();
    const QUrl fallbackUrl(QStringLiteral("qrc:/starship/api_examples.qml"));

    const QString hotPathEnv = qEnvironmentVariable("STARSHIP_API_EXAMPLES_QML").trimmed();
    QByteArray lastLoadedBytes;

    if (!hotPathEnv.isEmpty()) {
        const QFileInfo info(hotPathEnv);
        const QString absFile = info.absoluteFilePath();
        const QString absDir = info.absolutePath();
        const QUrl fileUrl = QUrl::fromLocalFile(absFile);

        bool loadedInitial = false;
        const QByteArray initialBytes = readFileBytes(absFile);
        if (!initialBytes.isEmpty() && loadContent(initialBytes, fileUrl)) {
            lastLoadedBytes = initialBytes;
            loadedInitial = true;
            std::fprintf(stderr, "[qml-hot-reload] Watching %s\n", absFile.toUtf8().constData());
        } else {
            std::fprintf(
                stderr,
                "[qml-hot-reload] Falling back to embedded QML (could not load %s)\n",
                absFile.toUtf8().constData()
            );
            if (!loadContent(fallbackBytes, fallbackUrl)) {
                return 1;
            }
            lastLoadedBytes = fallbackBytes;
        }
        (void)loadedInitial;

        auto *watcher = new QFileSystemWatcher(&engine);
        if (QFileInfo::exists(absDir)) {
            watcher->addPath(absDir);
        }
        if (QFileInfo::exists(absFile)) {
            watcher->addPath(absFile);
        }

        auto *debounce = new QTimer(&engine);
        debounce->setSingleShot(true);
        debounce->setInterval(60);

        auto scheduleReload = [debounce]() { debounce->start(); };
        QObject::connect(watcher, &QFileSystemWatcher::fileChanged, &engine, scheduleReload);
        QObject::connect(watcher, &QFileSystemWatcher::directoryChanged, &engine, scheduleReload);

        QObject::connect(
            debounce,
            &QTimer::timeout,
            &engine,
            [watcher, absFile, fileUrl, &lastLoadedBytes, &loadContent]() {
                if (QFileInfo::exists(absFile) && !watcher->files().contains(absFile)) {
                    watcher->addPath(absFile);
                }
                const QByteArray bytes = readFileBytes(absFile);
                if (bytes.isEmpty() || bytes == lastLoadedBytes) {
                    return;
                }
                if (loadContent(bytes, fileUrl)) {
                    lastLoadedBytes = bytes;
                    std::fprintf(
                        stderr,
                        "[qml-hot-reload] Reloaded %s\n",
                        absFile.toUtf8().constData()
                    );
                }
            }
        );
    } else {
        if (!loadContent(fallbackBytes, fallbackUrl)) {
            return 1;
        }
    }

    return app.exec();
}

extern "C" bool examples_encode_jpeg_rgba(
    const uint8_t *rgba,
    uint32_t width,
    uint32_t height,
    int quality,
    uint8_t **out_buf,
    size_t *out_len
) {
    if (!rgba || !out_buf || !out_len || width == 0u || height == 0u) {
        return false;
    }
    *out_buf = nullptr;
    *out_len = 0u;
    QImage img(
        rgba,
        static_cast<int>(width),
        static_cast<int>(height),
        static_cast<int>(width) * 4,
        QImage::Format_RGBA8888
    );
    QByteArray encoded;
    QBuffer buffer(&encoded);
    if (!buffer.open(QIODevice::WriteOnly)) {
        return false;
    }
    if (!img.save(&buffer, "JPEG", quality) || encoded.isEmpty()) {
        return false;
    }
    const size_t len = static_cast<size_t>(encoded.size());
    auto *copy = static_cast<uint8_t *>(std::malloc(len));
    if (!copy) {
        return false;
    }
    std::memcpy(copy, encoded.constData(), len);
    *out_buf = copy;
    *out_len = len;
    return true;
}

extern "C" void examples_free_bytes(uint8_t *ptr) {
    std::free(ptr);
}
