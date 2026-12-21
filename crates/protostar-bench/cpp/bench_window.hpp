#pragma once

#include <QMainWindow>
#include <QMap>
#include <QString>
#include <cstdint>

class QCheckBox;
class QComboBox;
class QDoubleSpinBox;
class QLabel;
class QPlainTextEdit;
class QPushButton;
class QSlider;
class QSpinBox;
class QTabWidget;
class QTableWidget;
class QTimer;
class QWidget;

class BenchWindow final : public QMainWindow {
    Q_OBJECT

public:
    explicit BenchWindow(void *ctx, QWidget *parent = nullptr);

private slots:
    void pollSnapshot();
    void flushDriveControls();
    void sendSpeed();
    void sendRpm();
    void sendHeartbeat();
    void toggleAttach();
    void injectFault();
    void toggleFreeze();
    void filterChanged();
    void packetSelectionChanged();

private:
    void applyTheme();
    QWidget *buildDriveTab();
    QWidget *buildDoorsTab();
    QWidget *buildWarningsTab();
    QWidget *buildClimateTiresTab();
    QWidget *buildLinkFaultsTab();
    void scheduleDriveEmit();
    void sendCommand(const QString &jsonCmd, const QString &okMessage, bool refreshNow = true);
    void setChipTone(QLabel *label, const QString &text, const QString &tone);
    void setMeterState(QLabel *statusLabel, QLabel *valueLabel,
                       const QString &status, const QString &tone,
                       const QString &value, const QString &valueTone);
    void renderSnapshot(const QString &jsonText);
    void renderPackets();

    void *m_ctx;
    QTimer *m_timer = nullptr;
    QTimer *m_driveTimer = nullptr;

    QLabel *m_sessionChip = nullptr;
    QLabel *m_sourceChip = nullptr;
    QLabel *m_receiverChip = nullptr;
    QLabel *m_noticeBanner = nullptr;

    QLabel *m_receiverDesc = nullptr;
    QLabel *m_adapterLabel = nullptr;

    // Top summary meter cards
    QLabel *m_speedStatus = nullptr;
    QLabel *m_speedValue = nullptr;
    QLabel *m_rpmStatus = nullptr;
    QLabel *m_rpmValue = nullptr;
    QLabel *m_gearStatus = nullptr;
    QLabel *m_gearValue = nullptr;
    QLabel *m_doorsStatus = nullptr;
    QLabel *m_doorsValue = nullptr;
    QLabel *m_warningsStatus = nullptr;
    QLabel *m_warningsValue = nullptr;
    QLabel *m_energyStatus = nullptr;
    QLabel *m_energyValue = nullptr;

    // Drive tab
    QDoubleSpinBox *m_speedSpin = nullptr;
    QSlider *m_speedSlider = nullptr;
    QPushButton *m_sendSpeedBtn = nullptr;
    QSpinBox *m_rpmSpin = nullptr;
    QSlider *m_rpmSlider = nullptr;
    QPushButton *m_sendRpmBtn = nullptr;
    QMap<int, QPushButton *> m_gearButtons;
    QDoubleSpinBox *m_fuelSpin = nullptr;
    QSlider *m_fuelSlider = nullptr;
    QDoubleSpinBox *m_evSpin = nullptr;
    QSlider *m_evSlider = nullptr;

    // Doors & Locks tab
    struct TogglePair {
        QPushButton *onBtn = nullptr;
        QPushButton *offBtn = nullptr;
    };
    TogglePair m_doorDriver;
    TogglePair m_doorPassenger;
    TogglePair m_doorRearLeft;
    TogglePair m_doorRearRight;
    TogglePair m_doorHood;
    TogglePair m_doorRear;
    TogglePair m_lockDriver;
    TogglePair m_lockPassenger;
    TogglePair m_lockRearLeft;
    TogglePair m_lockRearRight;

    // Warnings & Lights tab
    QMap<int, QPushButton *> m_turnButtons;
    TogglePair m_hazardToggle;
    QMap<int, QPushButton *> m_headlightButtons;

    // Climate & Tires tab
    QDoubleSpinBox *m_hvacDriverSpin = nullptr;
    QSlider *m_hvacDriverSlider = nullptr;
    QDoubleSpinBox *m_hvacPassengerSpin = nullptr;
    QSlider *m_hvacPassengerSlider = nullptr;
    QDoubleSpinBox *m_tireFlSpin = nullptr;
    QSlider *m_tireFlSlider = nullptr;
    QDoubleSpinBox *m_tireFrSpin = nullptr;
    QSlider *m_tireFrSlider = nullptr;
    QDoubleSpinBox *m_tireRlSpin = nullptr;
    QSlider *m_tireRlSlider = nullptr;
    QDoubleSpinBox *m_tireRrSpin = nullptr;
    QSlider *m_tireRrSlider = nullptr;

    // Link & Faults tab
    QCheckBox *m_periodicCheck = nullptr;
    QCheckBox *m_sourceReadyCheck = nullptr;
    QCheckBox *m_linkUpCheck = nullptr;
    QCheckBox *m_fragmentCheck = nullptr;
    QPushButton *m_heartbeatBtn = nullptr;
    QPushButton *m_attachBtn = nullptr;
    QComboBox *m_faultCombo = nullptr;
    QPushButton *m_injectBtn = nullptr;
    QLabel *m_feedbackLabel = nullptr;

    // Wire Monitor & Diagnostics
    QComboBox *m_filterCombo = nullptr;
    QPushButton *m_freezeBtn = nullptr;
    QTableWidget *m_packetTable = nullptr;
    QLabel *m_packetTitle = nullptr;
    QLabel *m_packetSize = nullptr;
    QPlainTextEdit *m_packetHex = nullptr;

    QPlainTextEdit *m_manifestView = nullptr;
    QPlainTextEdit *m_logsView = nullptr;
    QLabel *m_footerEndpoint = nullptr;

    bool m_syncingControls = false;
    bool m_speedEdited = false;
    bool m_rpmEdited = false;
    bool m_pendingLiveSpeed = false;
    bool m_pendingLiveRpm = false;
    double m_liveSpeedValue = 0.0;
    int m_liveRpmValue = 0;
    qint64 m_lastDriveEmitMs = 0;
    qint64 m_lastSpeedSliderMs = 0;
    qint64 m_lastRpmSliderMs = 0;
    qint64 m_lastAuxControlMs = 0;
    bool m_attached = false;
    bool m_frozen = false;
    qint64 m_selectedPacketId = -1;
    qint64 m_lastPacketRevision = -1;

    struct PacketItem {
        qint64 id = 0;
        double time = 0.0;
        QString direction;
        QString kind;
        bool hasSequence = false;
        int sequence = 0;
        QString crc;
        QString detail;
        QString issue;
        QString hex;
        int size = 0;
        bool truncated = false;
    };
    QList<PacketItem> m_livePackets;
    QList<PacketItem> m_frozenPackets;
};
