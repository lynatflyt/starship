#pragma once

#include <QObject>
#include <QString>
#include <QVariantMap>

struct ClusterSnapshotData {
    QString feedStatus = QStringLiteral("Waiting for vehicled");
    QString adapter = QStringLiteral("Adapter disconnected");
    QString details;
    QString capabilities;
    QString speed = QStringLiteral("—");
    double speedKmh = 0.0;
    bool speedValid = false;
    bool speedStale = false;
    QString door = QStringLiteral("Door status unavailable");
    bool doorOpen = false;
    QString rpm = QStringLiteral("Engine speed unavailable");
    QString driverLock = QStringLiteral("Driver lock unavailable");
};

class ClusterModel final : public QObject {
    Q_OBJECT
    Q_PROPERTY(QString feedStatus READ feedStatus NOTIFY changed)
    Q_PROPERTY(QString adapter READ adapter NOTIFY changed)
    Q_PROPERTY(QString details READ details NOTIFY changed)
    Q_PROPERTY(QString capabilities READ capabilities NOTIFY changed)
    Q_PROPERTY(QString speed READ speed NOTIFY changed)
    Q_PROPERTY(double speedKmh READ speedKmh NOTIFY changed)
    Q_PROPERTY(bool speedValid READ speedValid NOTIFY changed)
    Q_PROPERTY(bool speedStale READ speedStale NOTIFY changed)
    Q_PROPERTY(QString door READ door NOTIFY changed)
    Q_PROPERTY(bool doorOpen READ doorOpen NOTIFY changed)
    Q_PROPERTY(QString rpm READ rpm NOTIFY changed)
    Q_PROPERTY(QString driverLock READ driverLock NOTIFY changed)
    Q_PROPERTY(bool widgetActive READ widgetActive NOTIFY widgetChanged)
    Q_PROPERTY(QString widgetMode READ widgetMode NOTIFY widgetChanged)
    Q_PROPERTY(QString widgetId READ widgetId NOTIFY widgetChanged)
    Q_PROPERTY(QVariantMap widgetCard READ widgetCard NOTIFY widgetChanged)
    Q_PROPERTY(quint64 widgetFrameSeq READ widgetFrameSeq NOTIFY widgetChanged)
    Q_PROPERTY(int widgetFrameWidth READ widgetFrameWidth NOTIFY widgetChanged)
    Q_PROPERTY(int widgetFrameHeight READ widgetFrameHeight NOTIFY widgetChanged)

public:
    explicit ClusterModel(QObject *parent = nullptr);

    QString feedStatus() const { return m_data.feedStatus; }
    QString adapter() const { return m_data.adapter; }
    QString details() const { return m_data.details; }
    QString capabilities() const { return m_data.capabilities; }
    QString speed() const { return m_data.speed; }
    double speedKmh() const { return m_data.speedKmh; }
    bool speedValid() const { return m_data.speedValid; }
    bool speedStale() const { return m_data.speedStale; }
    QString door() const { return m_data.door; }
    bool doorOpen() const { return m_data.doorOpen; }
    QString rpm() const { return m_data.rpm; }
    QString driverLock() const { return m_data.driverLock; }
    bool widgetActive() const { return m_widgetActive; }
    QString widgetMode() const { return m_widgetMode; }
    QString widgetId() const { return m_widgetId; }
    QVariantMap widgetCard() const { return m_widgetCard; }
    quint64 widgetFrameSeq() const { return m_widgetFrameSeq; }
    int widgetFrameWidth() const { return m_widgetFrameWidth; }
    int widgetFrameHeight() const { return m_widgetFrameHeight; }

    void apply(ClusterSnapshotData next);
    void setWidgetIdle();
    void setWidgetCard(QString widgetId, QString cardKind, QVariantMap cardData);
    void setWidgetFrame(QString widgetId, quint64 seq, int width, int height);
    Q_INVOKABLE void reportSlotGeometry(int logicalWidth, int logicalHeight, double devicePixelRatio);

    void setGeometryCallback(void (*cb)(void *, uint32_t, uint32_t, uint16_t), void *ctx);

signals:
    void changed();
    void widgetChanged();

private:
    ClusterSnapshotData m_data;
    bool m_widgetActive = false;
    QString m_widgetMode = QStringLiteral("idle");
    QString m_widgetId;
    QVariantMap m_widgetCard;
    quint64 m_widgetFrameSeq = 0;
    int m_widgetFrameWidth = 0;
    int m_widgetFrameHeight = 0;
    uint32_t m_lastReportedW = 0;
    uint32_t m_lastReportedH = 0;
    uint16_t m_lastReportedScale = 0;
    void (*m_geometryCb)(void *, uint32_t, uint32_t, uint16_t) = nullptr;
    void *m_geometryCtx = nullptr;
};
