#pragma once

#include <QObject>
#include <QString>

struct WidgetViewData {
    QString title = QStringLiteral("Starship Dash Widget");
    QString subtitle = QStringLiteral("Zero-trust sandboxed ClusterWidget");
    QString maneuver = QStringLiteral("Ready for NavData");
    QString arrow = QStringLiteral("↑");
    QString distanceText = QStringLiteral("—");
    QString accentColor = QStringLiteral("#38bdf8");
    QString statusText = QStringLiteral("Initialized");
    qulonglong navSeq = 0;
    qulonglong heartbeatSeq = 0;
    qulonglong assetChunks = 0;
    qulonglong assetBytes = 0;
};

class WidgetModel final : public QObject {
    Q_OBJECT
    Q_PROPERTY(QString title READ title NOTIFY changed)
    Q_PROPERTY(QString subtitle READ subtitle NOTIFY changed)
    Q_PROPERTY(QString maneuver READ maneuver NOTIFY changed)
    Q_PROPERTY(QString arrow READ arrow NOTIFY changed)
    Q_PROPERTY(QString distanceText READ distanceText NOTIFY changed)
    Q_PROPERTY(QString accentColor READ accentColor NOTIFY changed)
    Q_PROPERTY(QString statusText READ statusText NOTIFY changed)
    Q_PROPERTY(qulonglong navSeq READ navSeq NOTIFY changed)
    Q_PROPERTY(qulonglong heartbeatSeq READ heartbeatSeq NOTIFY changed)
    Q_PROPERTY(qulonglong assetChunks READ assetChunks NOTIFY changed)
    Q_PROPERTY(qulonglong assetBytes READ assetBytes NOTIFY changed)

public:
    explicit WidgetModel(QObject *parent = nullptr);

    QString title() const { return m_data.title; }
    QString subtitle() const { return m_data.subtitle; }
    QString maneuver() const { return m_data.maneuver; }
    QString arrow() const { return m_data.arrow; }
    QString distanceText() const { return m_data.distanceText; }
    QString accentColor() const { return m_data.accentColor; }
    QString statusText() const { return m_data.statusText; }
    qulonglong navSeq() const { return m_data.navSeq; }
    qulonglong heartbeatSeq() const { return m_data.heartbeatSeq; }
    qulonglong assetChunks() const { return m_data.assetChunks; }
    qulonglong assetBytes() const { return m_data.assetBytes; }

    void apply(WidgetViewData next);

signals:
    void changed();

private:
    WidgetViewData m_data;
};
