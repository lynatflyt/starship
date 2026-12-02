#pragma once

#include <QObject>
#include <QString>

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
    Q_PROPERTY(bool widgetActive READ widgetActive NOTIFY widgetActiveChanged)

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

    void apply(ClusterSnapshotData next);
    void setWidgetActive(bool active);

signals:
    void changed();
    void widgetActiveChanged();

private:
    ClusterSnapshotData m_data;
    bool m_widgetActive = false;
};
