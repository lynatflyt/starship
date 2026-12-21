#include "cluster_model.hpp"
#include "shell_bridge.h"

#include <QByteArray>
#include <QFont>
#include <QFontDatabase>
#include <QGuiApplication>
#include <QImage>
#include <QJsonDocument>
#include <QJsonObject>
#include <QMetaObject>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickImageProvider>
#include <QStringList>
#include <QUrl>

#include <memory>
#include <mutex>

namespace {

constexpr uint32_t kMaxFrameWidth = 2048u;
constexpr uint32_t kMaxFrameHeight = 1536u;
constexpr uint32_t kMaxRawFrameWidth = 1024u;
constexpr uint32_t kMaxRawFrameHeight = 1024u;
constexpr size_t kMaxEncodedBytes = 1024u * 1024u;
constexpr uint8_t kFormatRgba8888 = 0;
constexpr uint8_t kFormatRgb888 = 1;
constexpr uint8_t kFormatPng = 2;
constexpr uint8_t kFormatJpeg = 3;

uint32_t readBe32(const unsigned char *p) {
    return (static_cast<uint32_t>(p[0]) << 24) |
           (static_cast<uint32_t>(p[1]) << 16) |
           (static_cast<uint32_t>(p[2]) << 8) |
           static_cast<uint32_t>(p[3]);
}

uint16_t readBe16(const unsigned char *p) {
    return static_cast<uint16_t>((static_cast<uint16_t>(p[0]) << 8) | static_cast<uint16_t>(p[1]));
}

bool parsePngDimensions(const unsigned char *data, size_t dataLen, uint32_t &outW, uint32_t &outH) {
    static constexpr unsigned char kPngSig[8] = {0x89, 'P', 'N', 'G', 0x0d, 0x0a, 0x1a, 0x0a};
    if (!data || dataLen < 33u) {
        return false;
    }
    for (size_t i = 0; i < 8u; ++i) {
        if (data[i] != kPngSig[i]) {
            return false;
        }
    }
    if (readBe32(data + 8) != 13u ||
        data[12] != 'I' || data[13] != 'H' || data[14] != 'D' || data[15] != 'R') {
        return false;
    }
    const uint32_t w = readBe32(data + 16);
    const uint32_t h = readBe32(data + 20);
    if (w == 0u || h == 0u) {
        return false;
    }
    outW = w;
    outH = h;
    return true;
}

bool parseJpegDimensions(const unsigned char *data, size_t dataLen, uint32_t &outW, uint32_t &outH) {
    if (!data || dataLen < 4u || data[0] != 0xffu || data[1] != 0xd8u) {
        return false;
    }
    size_t pos = 2u;
    while (pos < dataLen) {
        if (data[pos] != 0xffu) {
            return false;
        }
        while (pos < dataLen && data[pos] == 0xffu) {
            ++pos;
        }
        if (pos >= dataLen) {
            return false;
        }
        const uint8_t marker = data[pos++];
        if (marker == 0x01u || (marker >= 0xd0u && marker <= 0xd7u)) {
            continue;
        }
        if (marker == 0xd9u || marker == 0xdau || marker == 0x00u || marker == 0xd8u) {
            return false;
        }
        if (pos + 2u > dataLen) {
            return false;
        }
        const size_t segLen = readBe16(data + pos);
        if (segLen < 2u || pos + segLen > dataLen) {
            return false;
        }
        const bool isSof = (marker >= 0xc0u && marker <= 0xcfu) &&
                           marker != 0xc4u && marker != 0xc8u && marker != 0xccu;
        if (isSof) {
            if (segLen < 8u) {
                return false;
            }
            const uint32_t h = readBe16(data + pos + 3);
            const uint32_t w = readBe16(data + pos + 5);
            if (w == 0u || h == 0u) {
                return false;
            }
            outW = w;
            outH = h;
            return true;
        }
        pos += segLen;
    }
    return false;
}

bool validateEncodedHeaderMatches(
    uint32_t width,
    uint32_t height,
    uint8_t format,
    const unsigned char *data,
    size_t dataLen
) {
    if (!data || dataLen == 0u || dataLen > kMaxEncodedBytes ||
        width == 0u || height == 0u ||
        width > kMaxFrameWidth ||
        height > kMaxFrameHeight) {
        return false;
    }
    uint32_t encodedW = 0u;
    uint32_t encodedH = 0u;
    if (format == kFormatPng) {
        if (!parsePngDimensions(data, dataLen, encodedW, encodedH)) {
            return false;
        }
    } else if (format == kFormatJpeg) {
        if (!parseJpegDimensions(data, dataLen, encodedW, encodedH)) {
            return false;
        }
    } else {
        return false;
    }
    return encodedW == width && encodedH == height;
}

struct FrameStore {
    std::mutex mu;
    QImage image;
};

class ClusterFrameProvider final : public QQuickImageProvider {
public:
    explicit ClusterFrameProvider(std::shared_ptr<FrameStore> store)
        : QQuickImageProvider(QQuickImageProvider::Image), m_store(std::move(store)) {}

    QImage requestImage(const QString & /*id*/, QSize *size, const QSize &requestedSize) override {
        QImage img;
        {
            std::lock_guard<std::mutex> lock(m_store->mu);
            img = m_store->image;
        }
        if (img.isNull()) {
            img = QImage(1, 1, QImage::Format_RGBA8888);
            img.fill(Qt::transparent);
        }
        if (size) {
            *size = img.size();
        }
        if (requestedSize.width() > 0 && requestedSize.height() > 0 &&
            requestedSize != img.size()) {
            return img.scaled(requestedSize, Qt::KeepAspectRatio, Qt::SmoothTransformation);
        }
        return img;
    }

private:
    std::shared_ptr<FrameStore> m_store;
};

enum class PendingWidgetKind {
    None,
    Idle,
    Card,
    Frame,
};

struct PendingWidgetUpdate {
    PendingWidgetKind kind = PendingWidgetKind::None;
    QString widgetId;
    QString cardKind;
    QVariantMap cardData;
    quint64 frameSeq = 0;
    int frameWidth = 0;
    int frameHeight = 0;
};

QImage decodeValidatedImage(
    uint32_t width,
    uint32_t height,
    uint8_t format,
    const unsigned char *data,
    size_t dataLen
) {
    if (!data || dataLen == 0 || width == 0 || height == 0 ||
        width > kMaxFrameWidth ||
        height > kMaxFrameHeight) {
        return {};
    }

    const int w = static_cast<int>(width);
    const int h = static_cast<int>(height);

    switch (format) {
    case kFormatRgba8888: {
        if (width > kMaxRawFrameWidth || height > kMaxRawFrameHeight) {
            return {};
        }
        const size_t expected = static_cast<size_t>(width) * static_cast<size_t>(height) * 4u;
        if (dataLen != expected) {
            return {};
        }
        return QImage(data, w, h, w * 4, QImage::Format_RGBA8888).copy();
    }
    case kFormatRgb888: {
        if (width > kMaxRawFrameWidth || height > kMaxRawFrameHeight) {
            return {};
        }
        const size_t expected = static_cast<size_t>(width) * static_cast<size_t>(height) * 3u;
        if (dataLen != expected) {
            return {};
        }
        return QImage(data, w, h, w * 3, QImage::Format_RGB888).copy();
    }
    case kFormatPng:
    case kFormatJpeg: {
        // Validate encoded PNG IHDR / JPEG SOF dimensions BEFORE invoking QImage::fromData
        // so a small compressed frame cannot trigger oversized allocations or bypass bounds.
        if (!validateEncodedHeaderMatches(width, height, format, data, dataLen)) {
            return {};
        }
        const char *fmt = (format == kFormatPng) ? "PNG" : "JPEG";
        QImage decoded = QImage::fromData(data, static_cast<int>(dataLen), fmt);
        if (decoded.isNull() || decoded.width() != w || decoded.height() != h) {
            return {};
        }
        return decoded;
    }
    default:
        return {};
    }
}

} // namespace

struct ClusterModelHandle {
    std::mutex mu;
    bool alive = true;
    ClusterModel *model = nullptr;
    ClusterSnapshotData pending;
    bool hasPending = false;
    PendingWidgetUpdate pendingWidget;
    quint64 nextFrameSeq = 0;
    std::shared_ptr<FrameStore> frameStore = std::make_shared<FrameStore>();
    ClusterSlotGeometryFn geometryCb = nullptr;
    void *geometryCtx = nullptr;
};

ClusterModel::ClusterModel(QObject *parent) : QObject(parent) {}

void ClusterModel::apply(ClusterSnapshotData next) {
    m_data = std::move(next);
    emit changed();
}

void ClusterModel::setWidgetIdle() {
    if (!m_widgetActive && m_widgetMode == QStringLiteral("idle")) {
        return;
    }
    m_widgetActive = false;
    emit widgetChanged();
}

void ClusterModel::setWidgetCard(QString widgetId, QString cardKind, QVariantMap cardData) {
    m_widgetActive = true;
    m_widgetId = std::move(widgetId);
    m_widgetMode = std::move(cardKind);
    m_widgetCard = std::move(cardData);
    emit widgetChanged();
}

void ClusterModel::setWidgetFrame(QString widgetId, quint64 seq, int width, int height) {
    m_widgetActive = true;
    m_widgetId = std::move(widgetId);
    m_widgetMode = QStringLiteral("frame_stream");
    m_widgetFrameSeq = seq;
    m_widgetFrameWidth = width;
    m_widgetFrameHeight = height;
    emit widgetChanged();
}

void ClusterModel::setGeometryCallback(void (*cb)(void *, uint32_t, uint32_t, uint16_t), void *ctx) {
    m_geometryCb = cb;
    m_geometryCtx = ctx;
}

void ClusterModel::reportSlotGeometry(int logicalWidth, int logicalHeight, double devicePixelRatio) {
    if (logicalWidth <= 0 || logicalHeight <= 0) {
        return;
    }
    const uint32_t lw = static_cast<uint32_t>(logicalWidth);
    const uint32_t lh = static_cast<uint32_t>(logicalHeight);
    const double dpr = (devicePixelRatio >= 0.5 && devicePixelRatio <= 4.0) ? devicePixelRatio : 1.0;
    const uint16_t scaleX100 = static_cast<uint16_t>(dpr * 100.0 + 0.5);
    if (lw == m_lastReportedW && lh == m_lastReportedH && scaleX100 == m_lastReportedScale) {
        return;
    }
    m_lastReportedW = lw;
    m_lastReportedH = lh;
    m_lastReportedScale = scaleX100;
    if (m_geometryCb) {
        m_geometryCb(m_geometryCtx, lw, lh, scaleX100);
    }
}

extern "C" ClusterModelHandle *cluster_model_create(void) {
    return new ClusterModelHandle();
}

extern "C" void cluster_model_set_geometry_callback(
    ClusterModelHandle *handle,
    ClusterSlotGeometryFn cb,
    void *ctx
) {
    if (!handle) {
        return;
    }
    std::lock_guard<std::mutex> lock(handle->mu);
    handle->geometryCb = cb;
    handle->geometryCtx = ctx;
    if (handle->model) {
        handle->model->setGeometryCallback(cb, ctx);
    }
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

extern "C" bool cluster_model_set_widget_idle(ClusterModelHandle *handle) {
    if (!handle) {
        return false;
    }

    std::lock_guard<std::mutex> lock(handle->mu);
    if (!handle->alive) {
        return false;
    }
    if (!handle->model) {
        handle->pendingWidget.kind = PendingWidgetKind::Idle;
        return true;
    }

    ClusterModel *model = handle->model;
    return QMetaObject::invokeMethod(
        model,
        [model]() {
            model->setWidgetIdle();
        },
        Qt::QueuedConnection
    );
}

extern "C" bool cluster_model_set_widget_card(
    ClusterModelHandle *handle,
    const char *widget_id,
    const char *card_kind,
    const char *card_json
) {
    if (!handle || !card_kind || !card_json) {
        return false;
    }

    QJsonParseError err;
    QJsonDocument doc = QJsonDocument::fromJson(QByteArray(card_json), &err);
    if (err.error != QJsonParseError::NoError || !doc.isObject()) {
        return true;
    }

    QString wid = QString::fromUtf8(widget_id ? widget_id : "");
    QString kind = QString::fromUtf8(card_kind);
    QVariantMap map = doc.object().toVariantMap();

    std::lock_guard<std::mutex> lock(handle->mu);
    if (!handle->alive) {
        return false;
    }
    if (!handle->model) {
        handle->pendingWidget.kind = PendingWidgetKind::Card;
        handle->pendingWidget.widgetId = std::move(wid);
        handle->pendingWidget.cardKind = std::move(kind);
        handle->pendingWidget.cardData = std::move(map);
        return true;
    }

    ClusterModel *model = handle->model;
    return QMetaObject::invokeMethod(
        model,
        [model, wid = std::move(wid), kind = std::move(kind), map = std::move(map)]() mutable {
            model->setWidgetCard(std::move(wid), std::move(kind), std::move(map));
        },
        Qt::QueuedConnection
    );
}

extern "C" bool cluster_model_set_widget_frame(
    ClusterModelHandle *handle,
    const char *widget_id,
    uint32_t width,
    uint32_t height,
    uint8_t format,
    const unsigned char *data,
    size_t data_len
) {
    if (!handle) {
        return false;
    }

    QImage decoded = decodeValidatedImage(width, height, format, data, data_len);
    if (decoded.isNull()) {
        return true;
    }

    const int imgW = decoded.width();
    const int imgH = decoded.height();
    QString wid = QString::fromUtf8(widget_id ? widget_id : "");

    {
        std::lock_guard<std::mutex> frameLock(handle->frameStore->mu);
        handle->frameStore->image = std::move(decoded);
    }

    std::lock_guard<std::mutex> lock(handle->mu);
    if (!handle->alive) {
        return false;
    }
    const quint64 seq = ++handle->nextFrameSeq;
    if (!handle->model) {
        handle->pendingWidget.kind = PendingWidgetKind::Frame;
        handle->pendingWidget.widgetId = std::move(wid);
        handle->pendingWidget.frameSeq = seq;
        handle->pendingWidget.frameWidth = imgW;
        handle->pendingWidget.frameHeight = imgH;
        return true;
    }

    ClusterModel *model = handle->model;
    return QMetaObject::invokeMethod(
        model,
        [model, wid = std::move(wid), seq, imgW, imgH]() mutable {
            model->setWidgetFrame(std::move(wid), seq, imgW, imgH);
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
        switch (handle->pendingWidget.kind) {
        case PendingWidgetKind::None:
        case PendingWidgetKind::Idle:
            model.setWidgetIdle();
            break;
        case PendingWidgetKind::Card:
            model.setWidgetCard(
                std::move(handle->pendingWidget.widgetId),
                std::move(handle->pendingWidget.cardKind),
                std::move(handle->pendingWidget.cardData)
            );
            break;
        case PendingWidgetKind::Frame:
            model.setWidgetFrame(
                std::move(handle->pendingWidget.widgetId),
                handle->pendingWidget.frameSeq,
                handle->pendingWidget.frameWidth,
                handle->pendingWidget.frameHeight
            );
            break;
        }
        handle->pendingWidget.kind = PendingWidgetKind::None;
        model.setGeometryCallback(handle->geometryCb, handle->geometryCtx);
        handle->model = &model;
    }

    QQmlApplicationEngine engine;
    engine.addImageProvider(
        QStringLiteral("clusterwidget"),
        new ClusterFrameProvider(handle->frameStore)
    );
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

extern "C" bool cluster_validate_encoded_frame_header(
    uint32_t width,
    uint32_t height,
    uint8_t format,
    const unsigned char *data,
    size_t data_len
) {
    return validateEncodedHeaderMatches(width, height, format, data, data_len);
}

extern "C" void cluster_model_destroy(ClusterModelHandle *handle) {
    delete handle;
}
