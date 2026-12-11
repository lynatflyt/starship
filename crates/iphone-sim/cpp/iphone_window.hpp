#pragma once

#include <QList>
#include <QMainWindow>
#include <QString>

class QCheckBox;
class QComboBox;
class QDoubleSpinBox;
class QJsonArray;
class QJsonObject;
class QLabel;
class QLineEdit;
class QPlainTextEdit;
class QPushButton;
class QSlider;
class QSpinBox;
class QTableWidget;
class QTimer;

struct WireItem {
    qint64 id = 0;
    double timeSecs = 0.0;
    QString protocol;
    QString direction;
    QString summary;
    QString payload;
    int size = 0;
};

class IPhoneWindow final : public QMainWindow {
    Q_OBJECT

public:
    explicit IPhoneWindow(void *ctx, QWidget *parent = nullptr);
    ~IPhoneWindow() override = default;

private slots:
    void pollSnapshot();
    void togglePlugged();
    void toggleInternet();
    void onBatterySliderChanged(int value);
    void onBatterySpinChanged(int value);
    void onChargingToggled(bool checked);
    void flushBatteryControl();
    void sendNotification();
    void applyNotifyPreset(int preset);
    void onMapPresetChanged(int index);
    void sendMapHandoff();
    void setAuthPolicy(const QString &policy);
    void sendMediaAction(const QString &action);
    void toggleGpsPause();
    void toggleGpsStale();
    void toggleGpsDetach();
    void jumpGps();
    void jumpGpsToMapDest();
    void onFilterChanged();
    void onFreezeToggled(bool checked);
    void wireSelectionChanged();

private:
    void applyTheme();
    void setChipTone(QLabel *label, const QString &text, const QString &tone);
    void setMeterState(QLabel *statusLabel, QLabel *valueLabel,
                       const QString &status, const QString &tone,
                       const QString &value, const QString &valueTone = QString());
    bool sendCommandObj(const QJsonObject &obj, bool showStatus = true);
    void renderWireEvents();
    void renderNotifications(const QJsonArray &notifs);
    void scheduleBatteryEmit();

    void *m_ctx = nullptr;
    QTimer *m_pollTimer = nullptr;
    QTimer *m_batteryTimer = nullptr;

    // Header chips
    QLabel *m_usbChip = nullptr;
    QLabel *m_bleChip = nullptr;
    QLabel *m_netChip = nullptr;
    QLabel *m_gnssChip = nullptr;

    // Notice banner (errors / warnings)
    QLabel *m_noticeBanner = nullptr;

    // Top telemetry meter cards
    QLabel *m_batteryStatus = nullptr;
    QLabel *m_batteryValue = nullptr;
    QLabel *m_mediaStatus = nullptr;
    QLabel *m_mediaValue = nullptr;
    QLabel *m_ancsStatus = nullptr;
    QLabel *m_ancsValue = nullptr;
    QLabel *m_gnssStatus = nullptr;
    QLabel *m_gnssValue = nullptr;

    // Connection & Battery controls
    QLabel *m_deviceNameLabel = nullptr;
    QPushButton *m_plugBtn = nullptr;
    QPushButton *m_internetBtn = nullptr;
    QLabel *m_internetDetailLabel = nullptr;
    QSlider *m_batterySlider = nullptr;
    QSpinBox *m_batterySpin = nullptr;
    QCheckBox *m_chargingCheck = nullptr;

    // ANCS notification controls
    QLineEdit *m_notifTitle = nullptr;
    QLineEdit *m_notifMessage = nullptr;
    QLineEdit *m_notifAppId = nullptr;
    QComboBox *m_notifCategory = nullptr;
    QPushButton *m_sendNotifBtn = nullptr;

    // Companion (usbmuxd) controls
    QComboBox *m_mapPresetCombo = nullptr;
    QDoubleSpinBox *m_mapLatSpin = nullptr;
    QDoubleSpinBox *m_mapLonSpin = nullptr;
    QLineEdit *m_mapLabelEdit = nullptr;
    QPushButton *m_sendMapBtn = nullptr;
    QPushButton *m_authApproveBtn = nullptr;
    QPushButton *m_authDenyBtn = nullptr;

    // AVRCP media controls
    QLabel *m_mediaTrackDetail = nullptr;
    QPushButton *m_mediaPrevBtn = nullptr;
    QPushButton *m_mediaPlayBtn = nullptr;
    QPushButton *m_mediaPauseBtn = nullptr;
    QPushButton *m_mediaNextBtn = nullptr;

    // GNSS controls
    QPushButton *m_gpsPauseBtn = nullptr;
    QPushButton *m_gpsStaleBtn = nullptr;
    QPushButton *m_gpsDetachBtn = nullptr;
    QDoubleSpinBox *m_gpsLatSpin = nullptr;
    QDoubleSpinBox *m_gpsLonSpin = nullptr;
    QPushButton *m_gpsJumpBtn = nullptr;
    QPushButton *m_gpsJumpMapBtn = nullptr;

    // Wire protocol inspector
    QComboBox *m_wireFilterCombo = nullptr;
    QPushButton *m_wireFreezeBtn = nullptr;
    QLabel *m_wireCountLabel = nullptr;
    QTableWidget *m_wireTable = nullptr;
    QLabel *m_wireDetailTitle = nullptr;
    QLabel *m_wireDetailSize = nullptr;
    QPlainTextEdit *m_wirePayloadView = nullptr;

    // Active notifications & endpoints tab
    QTableWidget *m_notifTable = nullptr;
    QPlainTextEdit *m_endpointsView = nullptr;

    // Footer status bar
    QLabel *m_footerStatus = nullptr;
    QLabel *m_footerDir = nullptr;

    // Cached state
    bool m_syncingControls = false;
    bool m_pluggedIn = true;
    bool m_internetEnabled = true;
    bool m_gpsPaused = false;
    bool m_gpsStale = false;
    bool m_gpsDetached = false;
    bool m_pendingBattery = false;
    qint64 m_lastBatteryEmitMs = 0;
    qint64 m_lastBatteryInteractMs = 0;

    qint64 m_lastWireRevision = -1;
    bool m_wireFrozen = false;
    qint64 m_selectedWireId = -1;
    QList<WireItem> m_liveWire;
    QList<WireItem> m_frozenWire;
    QString m_lastNotifSig;
};
