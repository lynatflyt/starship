#include "iphone_window.hpp"
#include "iphone_bridge.h"

#include <QAbstractItemView>
#include <QApplication>
#include <QCheckBox>
#include <QColor>
#include <QComboBox>
#include <QDateTime>
#include <QDoubleSpinBox>
#include <QFileInfo>
#include <QFrame>
#include <QGridLayout>
#include <QGroupBox>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLabel>
#include <QLineEdit>
#include <QPlainTextEdit>
#include <QPushButton>
#include <QScrollArea>
#include <QSlider>
#include <QSpinBox>
#include <QSplitter>
#include <QStatusBar>
#include <QStyle>
#include <QTabWidget>
#include <QTableWidget>
#include <QTableWidgetItem>
#include <QTimer>
#include <QVBoxLayout>
#include <QWidget>
#include <QtGlobal>

namespace {

constexpr int kUiPollIntervalMs = 100;       // 10 Hz live state refresh
constexpr int kBatteryEmitIntervalMs = 80;   // smooth battery drag rate
constexpr qint64 kSliderSyncGraceMs = 350;

struct MapPreset {
    const char *label;
    double lat;
    double lon;
};

constexpr MapPreset kMapPresets[] = {
    {"Golden Gate Bridge", 37.8199, -122.4783},
    {"Ferry Building", 37.7955, -122.3937},
    {"Twin Peaks", 37.7544, -122.4477},
    {"Crissy Field", 37.8040, -122.4648},
    {"SFO Terminal 2", 37.6163, -122.3868},
};

QString colorForTone(const QString &tone) {
    if (tone == QStringLiteral("good")) return QStringLiteral("#22c55e");
    if (tone == QStringLiteral("warning")) return QStringLiteral("#f59e0b");
    if (tone == QStringLiteral("error")) return QStringLiteral("#ef4444");
    if (tone == QStringLiteral("info")) return QStringLiteral("#38bdf8");
    return QStringLiteral("#9fb0bd");
}

QColor colorForProtocol(const QString &proto) {
    if (proto == QStringLiteral("ANCS")) return QColor(QStringLiteral("#38bdf8"));
    if (proto == QStringLiteral("BLE")) return QColor(QStringLiteral("#818cf8"));
    if (proto == QStringLiteral("AVRCP")) return QColor(QStringLiteral("#c084fc"));
    if (proto == QStringLiteral("usbmuxd")) return QColor(QStringLiteral("#22c55e"));
    if (proto == QStringLiteral("NMEA")) return QColor(QStringLiteral("#f59e0b"));
    if (proto == QStringLiteral("NET")) return QColor(QStringLiteral("#14b8a6"));
    return QColor(QStringLiteral("#cbd5e1"));
}

QString formatMmSs(qint64 ms) {
    const qint64 totalSec = qMax<qint64>(0, ms / 1000);
    const qint64 mins = totalSec / 60;
    const qint64 secs = totalSec % 60;
    return QStringLiteral("%1:%2").arg(mins, 2, 10, QLatin1Char('0')).arg(secs, 2, 10, QLatin1Char('0'));
}

QFrame *makeMeterCard(const QString &title, const QString &canonicalName,
                      QLabel **outStatus, QLabel **outValue) {
    auto *card = new QFrame();
    card->setObjectName(QStringLiteral("meterCard"));
    auto *layout = new QVBoxLayout(card);
    layout->setContentsMargins(14, 12, 14, 12);
    layout->setSpacing(6);

    auto *head = new QHBoxLayout();
    auto *titleLabel = new QLabel(title);
    titleLabel->setObjectName(QStringLiteral("meterTitle"));
    auto *statusLabel = new QLabel(QStringLiteral("Starting"));
    statusLabel->setObjectName(QStringLiteral("badge"));
    head->addWidget(titleLabel);
    head->addStretch();
    head->addWidget(statusLabel);

    auto *valueLabel = new QLabel(QStringLiteral("—"));
    valueLabel->setObjectName(QStringLiteral("meterValue"));

    auto *codeLabel = new QLabel(canonicalName);
    codeLabel->setObjectName(QStringLiteral("signalCode"));

    layout->addLayout(head);
    layout->addWidget(valueLabel);
    layout->addWidget(codeLabel);

    *outStatus = statusLabel;
    *outValue = valueLabel;
    return card;
}

} // namespace

IPhoneWindow::IPhoneWindow(void *ctx, QWidget *parent)
    : QMainWindow(parent), m_ctx(ctx) {
    setWindowTitle(QStringLiteral("iPhone Bench — Starship Phone & GNSS Simulator"));
    resize(1360, 880);
    applyTheme();

    auto *central = new QWidget(this);
    auto *root = new QVBoxLayout(central);
    root->setContentsMargins(14, 12, 14, 8);
    root->setSpacing(10);

    // Header bar
    auto *header = new QHBoxLayout();
    auto *titleBox = new QVBoxLayout();
    titleBox->setSpacing(2);
    auto *title = new QLabel(QStringLiteral("iPhone Bench"));
    title->setObjectName(QStringLiteral("brandTitle"));
    auto *subtitle = new QLabel(
        QStringLiteral("Apple ANCS · BLE BAS/CTS · AVRCP · usbmuxd :49401 · USB Tether · NMEA 0183"));
    subtitle->setObjectName(QStringLiteral("subtle"));
    titleBox->addWidget(title);
    titleBox->addWidget(subtitle);

    m_usbChip = new QLabel(QStringLiteral("USB Starting"));
    m_usbChip->setObjectName(QStringLiteral("chip"));
    m_bleChip = new QLabel(QStringLiteral("BLE Starting"));
    m_bleChip->setObjectName(QStringLiteral("chip"));
    m_netChip = new QLabel(QStringLiteral("NET Starting"));
    m_netChip->setObjectName(QStringLiteral("chip"));
    m_gnssChip = new QLabel(QStringLiteral("GNSS Starting"));
    m_gnssChip->setObjectName(QStringLiteral("chip"));

    header->addLayout(titleBox);
    header->addStretch();
    header->addWidget(m_usbChip);
    header->addWidget(m_bleChip);
    header->addWidget(m_netChip);
    header->addWidget(m_gnssChip);
    root->addLayout(header);

    // Notice banner (hidden unless error/warning)
    m_noticeBanner = new QLabel();
    m_noticeBanner->setObjectName(QStringLiteral("noticeBanner"));
    m_noticeBanner->setWordWrap(true);
    m_noticeBanner->setVisible(false);
    root->addWidget(m_noticeBanner);

    // Top 4 Telemetry Meter Cards
    auto *telemetryGroup = new QGroupBox(QStringLiteral("Live Device Telemetry"));
    auto *telemetryLayout = new QHBoxLayout(telemetryGroup);
    telemetryLayout->setSpacing(10);

    telemetryLayout->addWidget(makeMeterCard(
        QStringLiteral("Phone & Battery"), QStringLiteral("BLE BAS 0x2A19 · usbmuxd"),
        &m_batteryStatus, &m_batteryValue), 1);
    telemetryLayout->addWidget(makeMeterCard(
        QStringLiteral("Bluetooth Audio"), QStringLiteral("BlueZ AVRCP MediaPlayer1"),
        &m_mediaStatus, &m_mediaValue), 1);
    telemetryLayout->addWidget(makeMeterCard(
        QStringLiteral("ANCS Alerts"), QStringLiteral("7905F431 · 20B ATT MTU"),
        &m_ancsStatus, &m_ancsValue), 1);
    telemetryLayout->addWidget(makeMeterCard(
        QStringLiteral("GNSS Receiver"), QStringLiteral("NMEA 0183 GGA/RMC PTY"),
        &m_gnssStatus, &m_gnssValue), 1);

    root->addWidget(telemetryGroup);

    // Main horizontal splitter: Controls (left) | Inspector (right)
    auto *splitter = new QSplitter(Qt::Horizontal);
    splitter->setChildrenCollapsible(false);

    // ================= LEFT PANE: SCROLLABLE CONTROLS =================
    auto *controlsScroll = new QScrollArea();
    controlsScroll->setWidgetResizable(true);
    controlsScroll->setFrameShape(QFrame::NoFrame);
    auto *controlsContainer = new QWidget();
    auto *controlsLayout = new QVBoxLayout(controlsContainer);
    controlsLayout->setContentsMargins(0, 0, 6, 0);
    controlsLayout->setSpacing(10);

    // 1) Connection, Internet Tether & Battery
    auto *connGroup = new QGroupBox(QStringLiteral("Connection, Internet Tether & Battery"));
    auto *connLayout = new QVBoxLayout(connGroup);
    connLayout->setSpacing(8);

    auto *plugRow = new QHBoxLayout();
    m_deviceNameLabel = new QLabel(QStringLiteral("iPhone 16 Pro (Sim)"));
    m_deviceNameLabel->setObjectName(QStringLiteral("meterTitle"));
    m_internetBtn = new QPushButton(QStringLiteral("Internet: ON"));
    m_internetBtn->setCheckable(true);
    m_internetBtn->setChecked(true);
    m_internetBtn->setMinimumWidth(130);
    m_plugBtn = new QPushButton(QStringLiteral("Unplug iPhone"));
    m_plugBtn->setMinimumWidth(130);
    plugRow->addWidget(m_deviceNameLabel);
    plugRow->addStretch();
    plugRow->addWidget(m_internetBtn);
    plugRow->addWidget(m_plugBtn);
    connLayout->addLayout(plugRow);

    m_internetDetailLabel = new QLabel(QStringLiteral("Checking local netns / QEMU WAN backend…"));
    m_internetDetailLabel->setObjectName(QStringLiteral("subtle"));
    m_internetDetailLabel->setWordWrap(true);
    connLayout->addWidget(m_internetDetailLabel);

    auto *batRow = new QHBoxLayout();
    auto *batLbl = new QLabel(QStringLiteral("Battery"));
    batLbl->setObjectName(QStringLiteral("subtle"));
    m_batterySlider = new QSlider(Qt::Horizontal);
    m_batterySlider->setRange(0, 100);
    m_batterySlider->setValue(84);
    m_batterySpin = new QSpinBox();
    m_batterySpin->setRange(0, 100);
    m_batterySpin->setSuffix(QStringLiteral("%"));
    m_batterySpin->setValue(84);
    m_batterySpin->setFixedWidth(74);
    m_chargingCheck = new QCheckBox(QStringLiteral("Charging"));
    m_chargingCheck->setChecked(true);
    batRow->addWidget(batLbl);
    batRow->addWidget(m_batterySlider, 1);
    batRow->addWidget(m_batterySpin);
    batRow->addWidget(m_chargingCheck);
    connLayout->addLayout(batRow);
    controlsLayout->addWidget(connGroup);

    // 2) Apple ANCS Notifications
    auto *ancsGroup = new QGroupBox(QStringLiteral("Apple ANCS Notifications (BLE GATT)"));
    auto *ancsLayout = new QVBoxLayout(ancsGroup);
    ancsLayout->setSpacing(8);

    auto *presetRow = new QHBoxLayout();
    auto *presetLbl = new QLabel(QStringLiteral("Presets:"));
    presetLbl->setObjectName(QStringLiteral("subtle"));
    auto *smsPresetBtn = new QPushButton(QStringLiteral("SMS"));
    auto *callPresetBtn = new QPushButton(QStringLiteral("Incoming Call"));
    auto *calPresetBtn = new QPushButton(QStringLiteral("Calendar"));
    auto *mtuPresetBtn = new QPushButton(QStringLiteral("Long MTU"));
    presetRow->addWidget(presetLbl);
    presetRow->addWidget(smsPresetBtn);
    presetRow->addWidget(callPresetBtn);
    presetRow->addWidget(calPresetBtn);
    presetRow->addWidget(mtuPresetBtn);
    presetRow->addStretch();
    ancsLayout->addLayout(presetRow);

    auto *ancsGrid = new QGridLayout();
    ancsGrid->setHorizontalSpacing(8);
    ancsGrid->setVerticalSpacing(6);
    m_notifTitle = new QLineEdit(QStringLiteral("Alex"));
    m_notifTitle->setPlaceholderText(QStringLiteral("Notification title"));
    m_notifMessage = new QLineEdit(QStringLiteral("Grabbing coffee before the drive — need anything?"));
    m_notifMessage->setPlaceholderText(QStringLiteral("Message body (auto-chunked to 20B ATT MTU)"));
    m_notifCategory = new QComboBox();
    m_notifCategory->addItem(QStringLiteral("Message"), QStringLiteral("message"));
    m_notifCategory->addItem(QStringLiteral("Incoming Call"), QStringLiteral("incoming_call"));
    m_notifCategory->addItem(QStringLiteral("Calendar"), QStringLiteral("calendar"));
    m_notifCategory->addItem(QStringLiteral("Navigation"), QStringLiteral("navigation"));
    m_notifCategory->addItem(QStringLiteral("Social"), QStringLiteral("social"));
    m_notifCategory->addItem(QStringLiteral("Other"), QStringLiteral("other"));
    m_notifAppId = new QLineEdit(QStringLiteral("com.apple.MobileSMS"));

    ancsGrid->addWidget(new QLabel(QStringLiteral("Title")), 0, 0);
    ancsGrid->addWidget(m_notifTitle, 0, 1);
    ancsGrid->addWidget(new QLabel(QStringLiteral("Category")), 0, 2);
    ancsGrid->addWidget(m_notifCategory, 0, 3);
    ancsGrid->addWidget(new QLabel(QStringLiteral("Message")), 1, 0);
    ancsGrid->addWidget(m_notifMessage, 1, 1, 1, 3);
    ancsGrid->addWidget(new QLabel(QStringLiteral("App ID")), 2, 0);
    ancsGrid->addWidget(m_notifAppId, 2, 1, 1, 2);
    m_sendNotifBtn = new QPushButton(QStringLiteral("Send ANCS Alert"));
    m_sendNotifBtn->setObjectName(QStringLiteral("primaryButton"));
    ancsGrid->addWidget(m_sendNotifBtn, 2, 3);
    ancsLayout->addLayout(ancsGrid);
    controlsLayout->addWidget(ancsGroup);

    // 3) iOS Companion (usbmuxd :49401)
    auto *compGroup = new QGroupBox(QStringLiteral("iOS Companion (usbmuxd TCP :49401)"));
    auto *compLayout = new QVBoxLayout(compGroup);
    compLayout->setSpacing(8);

    auto *mapPresetRow = new QHBoxLayout();
    auto *destLbl = new QLabel(QStringLiteral("Destination"));
    destLbl->setObjectName(QStringLiteral("subtle"));
    m_mapPresetCombo = new QComboBox();
    for (const auto &p : kMapPresets) {
        m_mapPresetCombo->addItem(QString::fromUtf8(p.label));
    }
    m_sendMapBtn = new QPushButton(QStringLiteral("Send Map → Starship Maps"));
    m_sendMapBtn->setObjectName(QStringLiteral("primaryButton"));
    mapPresetRow->addWidget(destLbl);
    mapPresetRow->addWidget(m_mapPresetCombo, 1);
    mapPresetRow->addWidget(m_sendMapBtn);
    compLayout->addLayout(mapPresetRow);

    auto *mapCoordsRow = new QHBoxLayout();
    m_mapLatSpin = new QDoubleSpinBox();
    m_mapLatSpin->setRange(-90.0, 90.0);
    m_mapLatSpin->setDecimals(5);
    m_mapLatSpin->setSingleStep(0.005);
    m_mapLatSpin->setValue(kMapPresets[0].lat);
    m_mapLonSpin = new QDoubleSpinBox();
    m_mapLonSpin->setRange(-180.0, 180.0);
    m_mapLonSpin->setDecimals(5);
    m_mapLonSpin->setSingleStep(0.005);
    m_mapLonSpin->setValue(kMapPresets[0].lon);
    m_mapLabelEdit = new QLineEdit(QString::fromUtf8(kMapPresets[0].label));
    mapCoordsRow->addWidget(new QLabel(QStringLiteral("Lat")));
    mapCoordsRow->addWidget(m_mapLatSpin);
    mapCoordsRow->addWidget(new QLabel(QStringLiteral("Lon")));
    mapCoordsRow->addWidget(m_mapLonSpin);
    mapCoordsRow->addWidget(new QLabel(QStringLiteral("Label")));
    mapCoordsRow->addWidget(m_mapLabelEdit, 1);
    compLayout->addLayout(mapCoordsRow);

    auto *authRow = new QHBoxLayout();
    auto *authLbl = new QLabel(QStringLiteral("Face ID Auth Handoff Policy:"));
    authLbl->setObjectName(QStringLiteral("subtle"));
    m_authApproveBtn = new QPushButton(QStringLiteral("Auto-Approve"));
    m_authApproveBtn->setCheckable(true);
    m_authApproveBtn->setChecked(true);
    m_authDenyBtn = new QPushButton(QStringLiteral("Decline"));
    m_authDenyBtn->setCheckable(true);
    authRow->addWidget(authLbl);
    authRow->addStretch();
    authRow->addWidget(m_authApproveBtn);
    authRow->addWidget(m_authDenyBtn);
    compLayout->addLayout(authRow);
    controlsLayout->addWidget(compGroup);

    // 4) Bluetooth AVRCP Media
    auto *mediaGroup = new QGroupBox(QStringLiteral("Bluetooth AVRCP Media (MediaPlayer1)"));
    auto *mediaLayout = new QVBoxLayout(mediaGroup);
    mediaLayout->setSpacing(6);

    m_mediaTrackDetail = new QLabel(QStringLiteral("—"));
    m_mediaTrackDetail->setObjectName(QStringLiteral("subtle"));
    mediaLayout->addWidget(m_mediaTrackDetail);

    auto *mediaBtns = new QHBoxLayout();
    m_mediaPrevBtn = new QPushButton(QStringLiteral("⏮ Prev"));
    m_mediaPlayBtn = new QPushButton(QStringLiteral("▶ Play"));
    m_mediaPauseBtn = new QPushButton(QStringLiteral("⏸ Pause"));
    m_mediaNextBtn = new QPushButton(QStringLiteral("⏭ Next"));
    mediaBtns->addWidget(m_mediaPrevBtn);
    mediaBtns->addWidget(m_mediaPlayBtn);
    mediaBtns->addWidget(m_mediaPauseBtn);
    mediaBtns->addWidget(m_mediaNextBtn);
    mediaLayout->addLayout(mediaBtns);
    controlsLayout->addWidget(mediaGroup);

    // 5) GNSS Receiver (NMEA 0183 PTY)
    auto *gnssGroup = new QGroupBox(QStringLiteral("GNSS Receiver (NMEA 0183 PTY)"));
    auto *gnssLayout = new QVBoxLayout(gnssGroup);
    gnssLayout->setSpacing(8);

    auto *gnssToggleRow = new QHBoxLayout();
    m_gpsPauseBtn = new QPushButton(QStringLiteral("Pause Route"));
    m_gpsPauseBtn->setCheckable(true);
    m_gpsStaleBtn = new QPushButton(QStringLiteral("Stale Fix (V)"));
    m_gpsStaleBtn->setCheckable(true);
    m_gpsDetachBtn = new QPushButton(QStringLiteral("Detach PTY"));
    m_gpsDetachBtn->setCheckable(true);
    gnssToggleRow->addWidget(m_gpsPauseBtn);
    gnssToggleRow->addWidget(m_gpsStaleBtn);
    gnssToggleRow->addWidget(m_gpsDetachBtn);
    gnssLayout->addLayout(gnssToggleRow);

    auto *gnssJumpRow = new QHBoxLayout();
    m_gpsLatSpin = new QDoubleSpinBox();
    m_gpsLatSpin->setRange(-90.0, 90.0);
    m_gpsLatSpin->setDecimals(5);
    m_gpsLatSpin->setSingleStep(0.005);
    m_gpsLatSpin->setValue(37.77490);
    m_gpsLonSpin = new QDoubleSpinBox();
    m_gpsLonSpin->setRange(-180.0, 180.0);
    m_gpsLonSpin->setDecimals(5);
    m_gpsLonSpin->setSingleStep(0.005);
    m_gpsLonSpin->setValue(-122.41940);
    m_gpsJumpBtn = new QPushButton(QStringLiteral("Jump GNSS"));
    m_gpsJumpMapBtn = new QPushButton(QStringLiteral("Jump to Map Dest"));
    gnssJumpRow->addWidget(new QLabel(QStringLiteral("Lat")));
    gnssJumpRow->addWidget(m_gpsLatSpin);
    gnssJumpRow->addWidget(new QLabel(QStringLiteral("Lon")));
    gnssJumpRow->addWidget(m_gpsLonSpin);
    gnssJumpRow->addWidget(m_gpsJumpBtn);
    gnssJumpRow->addWidget(m_gpsJumpMapBtn);
    gnssLayout->addLayout(gnssJumpRow);
    controlsLayout->addWidget(gnssGroup);

    controlsLayout->addStretch();
    controlsScroll->setWidget(controlsContainer);
    splitter->addWidget(controlsScroll);

    // ================= RIGHT PANE: INSPECTOR TABS =================
    auto *tabs = new QTabWidget();

    // Tab 1: Wire Protocol Inspector
    auto *wireTab = new QWidget();
    auto *wireLayout = new QVBoxLayout(wireTab);
    wireLayout->setContentsMargins(10, 10, 10, 10);
    wireLayout->setSpacing(8);

    auto *wireBar = new QHBoxLayout();
    auto *filterLbl = new QLabel(QStringLiteral("Protocol:"));
    filterLbl->setObjectName(QStringLiteral("subtle"));
    m_wireFilterCombo = new QComboBox();
    m_wireFilterCombo->addItem(QStringLiteral("All protocols"), QStringLiteral("ALL"));
    m_wireFilterCombo->addItem(QStringLiteral("ANCS (BLE Notifications)"), QStringLiteral("ANCS"));
    m_wireFilterCombo->addItem(QStringLiteral("BLE (BAS / CTS / GATT)"), QStringLiteral("BLE"));
    m_wireFilterCombo->addItem(QStringLiteral("AVRCP (MediaPlayer1)"), QStringLiteral("AVRCP"));
    m_wireFilterCombo->addItem(QStringLiteral("usbmuxd (USB Companion)"), QStringLiteral("usbmuxd"));
    m_wireFilterCombo->addItem(QStringLiteral("NET (Internet / Tether)"), QStringLiteral("NET"));
    m_wireFilterCombo->addItem(QStringLiteral("NMEA 0183 (GNSS PTY)"), QStringLiteral("NMEA"));

    m_wireFreezeBtn = new QPushButton(QStringLiteral("Freeze"));
    m_wireFreezeBtn->setCheckable(true);
    m_wireCountLabel = new QLabel(QStringLiteral("0 frames"));
    m_wireCountLabel->setObjectName(QStringLiteral("subtle"));

    wireBar->addWidget(filterLbl);
    wireBar->addWidget(m_wireFilterCombo);
    wireBar->addWidget(m_wireFreezeBtn);
    wireBar->addStretch();
    wireBar->addWidget(m_wireCountLabel);
    wireLayout->addLayout(wireBar);

    auto *wireSplit = new QSplitter(Qt::Vertical);
    wireSplit->setChildrenCollapsible(false);

    m_wireTable = new QTableWidget(0, 5);
    m_wireTable->setHorizontalHeaderLabels({
        QStringLiteral("Time"),
        QStringLiteral("Proto"),
        QStringLiteral("Direction"),
        QStringLiteral("Bytes"),
        QStringLiteral("Summary"),
    });
    m_wireTable->setSelectionBehavior(QAbstractItemView::SelectRows);
    m_wireTable->setSelectionMode(QAbstractItemView::SingleSelection);
    m_wireTable->setEditTriggers(QAbstractItemView::NoEditTriggers);
    m_wireTable->setAlternatingRowColors(true);
    m_wireTable->verticalHeader()->setVisible(false);
    m_wireTable->verticalHeader()->setDefaultSectionSize(24);
    m_wireTable->horizontalHeader()->setStretchLastSection(true);
    m_wireTable->setColumnWidth(0, 74);
    m_wireTable->setColumnWidth(1, 76);
    m_wireTable->setColumnWidth(2, 92);
    m_wireTable->setColumnWidth(3, 56);
    wireSplit->addWidget(m_wireTable);

    auto *payloadBox = new QWidget();
    auto *payloadLayout = new QVBoxLayout(payloadBox);
    payloadLayout->setContentsMargins(0, 6, 0, 0);
    payloadLayout->setSpacing(4);
    auto *payloadHead = new QHBoxLayout();
    m_wireDetailTitle = new QLabel(QStringLiteral("Select a wire frame to inspect raw payload"));
    m_wireDetailTitle->setObjectName(QStringLiteral("meterTitle"));
    m_wireDetailSize = new QLabel();
    m_wireDetailSize->setObjectName(QStringLiteral("subtle"));
    payloadHead->addWidget(m_wireDetailTitle, 1);
    payloadHead->addWidget(m_wireDetailSize);
    payloadLayout->addLayout(payloadHead);

    m_wirePayloadView = new QPlainTextEdit();
    m_wirePayloadView->setReadOnly(true);
    m_wirePayloadView->setLineWrapMode(QPlainTextEdit::NoWrap);
    payloadLayout->addWidget(m_wirePayloadView, 1);
    wireSplit->addWidget(payloadBox);
    wireSplit->setSizes({380, 190});

    wireLayout->addWidget(wireSplit, 1);
    tabs->addTab(wireTab, QStringLiteral("Wire Protocol Inspector"));

    // Tab 2: Active Notifications & Endpoints
    auto *stateTab = new QWidget();
    auto *stateLayout = new QVBoxLayout(stateTab);
    stateLayout->setContentsMargins(10, 10, 10, 10);
    stateLayout->setSpacing(10);

    auto *notifLbl = new QLabel(
        QStringLiteral("Active ANCS Notification Queue (updates live when Starship dismisses via Control Point)"));
    notifLbl->setObjectName(QStringLiteral("subtle"));
    stateLayout->addWidget(notifLbl);

    m_notifTable = new QTableWidget(0, 5);
    m_notifTable->setHorizontalHeaderLabels({
        QStringLiteral("UID"),
        QStringLiteral("App"),
        QStringLiteral("Category"),
        QStringLiteral("Title"),
        QStringLiteral("Message"),
    });
    m_notifTable->setSelectionBehavior(QAbstractItemView::SelectRows);
    m_notifTable->setEditTriggers(QAbstractItemView::NoEditTriggers);
    m_notifTable->setAlternatingRowColors(true);
    m_notifTable->verticalHeader()->setVisible(false);
    m_notifTable->verticalHeader()->setDefaultSectionSize(24);
    m_notifTable->horizontalHeader()->setStretchLastSection(true);
    m_notifTable->setColumnWidth(0, 52);
    m_notifTable->setColumnWidth(1, 100);
    m_notifTable->setColumnWidth(2, 100);
    m_notifTable->setColumnWidth(3, 130);
    stateLayout->addWidget(m_notifTable, 2);

    auto *epLbl = new QLabel(QStringLiteral("Active Real-Protocol Endpoints (auto-bound by `make local-infotainment`)"));
    epLbl->setObjectName(QStringLiteral("subtle"));
    stateLayout->addWidget(epLbl);

    m_endpointsView = new QPlainTextEdit();
    m_endpointsView->setReadOnly(true);
    m_endpointsView->setMaximumHeight(150);
    stateLayout->addWidget(m_endpointsView, 1);

    tabs->addTab(stateTab, QStringLiteral("Notifications & Endpoints"));

    splitter->addWidget(tabs);
    splitter->setSizes({590, 740});
    root->addWidget(splitter, 1);

    setCentralWidget(central);

    // Status bar
    m_footerStatus = new QLabel(QStringLiteral("Ready — real NMEA, usbmuxd, BlueZ, and Net tether controllers active"));
    m_footerStatus->setObjectName(QStringLiteral("subtle"));
    m_footerDir = new QLabel();
    m_footerDir->setObjectName(QStringLiteral("signalCode"));
    statusBar()->addWidget(m_footerStatus, 1);
    statusBar()->addPermanentWidget(m_footerDir);

    // Wire signals
    connect(m_plugBtn, &QPushButton::clicked, this, &IPhoneWindow::togglePlugged);
    connect(m_internetBtn, &QPushButton::clicked, this, &IPhoneWindow::toggleInternet);
    connect(m_batterySlider, &QSlider::valueChanged, this, &IPhoneWindow::onBatterySliderChanged);
    connect(m_batterySpin, QOverload<int>::of(&QSpinBox::valueChanged),
            this, &IPhoneWindow::onBatterySpinChanged);
    connect(m_chargingCheck, &QCheckBox::toggled, this, &IPhoneWindow::onChargingToggled);

    connect(smsPresetBtn, &QPushButton::clicked, this, [this]() { applyNotifyPreset(0); });
    connect(callPresetBtn, &QPushButton::clicked, this, [this]() { applyNotifyPreset(1); });
    connect(calPresetBtn, &QPushButton::clicked, this, [this]() { applyNotifyPreset(2); });
    connect(mtuPresetBtn, &QPushButton::clicked, this, [this]() { applyNotifyPreset(3); });
    connect(m_sendNotifBtn, &QPushButton::clicked, this, &IPhoneWindow::sendNotification);

    connect(m_mapPresetCombo, QOverload<int>::of(&QComboBox::currentIndexChanged),
            this, &IPhoneWindow::onMapPresetChanged);
    connect(m_sendMapBtn, &QPushButton::clicked, this, &IPhoneWindow::sendMapHandoff);
    connect(m_authApproveBtn, &QPushButton::clicked, this, [this]() {
        setAuthPolicy(QStringLiteral("approve"));
    });
    connect(m_authDenyBtn, &QPushButton::clicked, this, [this]() {
        setAuthPolicy(QStringLiteral("deny"));
    });

    connect(m_mediaPrevBtn, &QPushButton::clicked, this, [this]() {
        sendMediaAction(QStringLiteral("previous"));
    });
    connect(m_mediaPlayBtn, &QPushButton::clicked, this, [this]() {
        sendMediaAction(QStringLiteral("play"));
    });
    connect(m_mediaPauseBtn, &QPushButton::clicked, this, [this]() {
        sendMediaAction(QStringLiteral("pause"));
    });
    connect(m_mediaNextBtn, &QPushButton::clicked, this, [this]() {
        sendMediaAction(QStringLiteral("next"));
    });

    connect(m_gpsPauseBtn, &QPushButton::clicked, this, &IPhoneWindow::toggleGpsPause);
    connect(m_gpsStaleBtn, &QPushButton::clicked, this, &IPhoneWindow::toggleGpsStale);
    connect(m_gpsDetachBtn, &QPushButton::clicked, this, &IPhoneWindow::toggleGpsDetach);
    connect(m_gpsJumpBtn, &QPushButton::clicked, this, &IPhoneWindow::jumpGps);
    connect(m_gpsJumpMapBtn, &QPushButton::clicked, this, &IPhoneWindow::jumpGpsToMapDest);

    connect(m_wireFilterCombo, QOverload<int>::of(&QComboBox::currentIndexChanged),
            this, &IPhoneWindow::onFilterChanged);
    connect(m_wireFreezeBtn, &QPushButton::toggled, this, &IPhoneWindow::onFreezeToggled);
    connect(m_wireTable, &QTableWidget::itemSelectionChanged,
            this, &IPhoneWindow::wireSelectionChanged);

    m_batteryTimer = new QTimer(this);
    m_batteryTimer->setSingleShot(true);
    m_batteryTimer->setInterval(kBatteryEmitIntervalMs);
    connect(m_batteryTimer, &QTimer::timeout, this, &IPhoneWindow::flushBatteryControl);

    m_pollTimer = new QTimer(this);
    connect(m_pollTimer, &QTimer::timeout, this, &IPhoneWindow::pollSnapshot);
    m_pollTimer->start(kUiPollIntervalMs);
    pollSnapshot();
}

void IPhoneWindow::applyTheme() {
    setStyleSheet(QStringLiteral(R"(
        QMainWindow, QWidget {
            background-color: #0e1418;
            color: #e6eef4;
            font-family: "DejaVu Sans", "Inter", sans-serif;
            font-size: 13px;
        }
        QGroupBox {
            background-color: #141d22;
            border: 1px solid #26353d;
            border-radius: 8px;
            margin-top: 12px;
            padding: 12px 10px 10px 10px;
            font-weight: 600;
        }
        QGroupBox::title {
            subcontrol-origin: margin;
            left: 12px;
            padding: 0 6px;
            color: #9cb2c0;
        }
        QFrame#meterCard {
            background-color: #10171b;
            border: 1px solid #25343c;
            border-radius: 6px;
        }
        QLabel#brandTitle {
            font-size: 19px;
            font-weight: 700;
            color: #f3f7fa;
        }
        QLabel#meterTitle {
            font-size: 13px;
            font-weight: 600;
            color: #d9e4ec;
        }
        QLabel#meterValue {
            font-size: 20px;
            font-weight: 700;
            color: #f4f8fb;
        }
        QLabel#signalCode {
            font-family: "DejaVu Sans Mono", monospace;
            font-size: 11px;
            color: #7c93a3;
        }
        QLabel#subtle {
            color: #95abb9;
            font-size: 12px;
        }
        QLabel#chip, QLabel#badge {
            background-color: #19252c;
            border: 1px solid #2d3f4a;
            border-radius: 10px;
            padding: 3px 9px;
            font-size: 11px;
            font-weight: 600;
        }
        QLabel#noticeBanner {
            background-color: #362712;
            border: 1px solid #8c6323;
            border-radius: 6px;
            padding: 8px 10px;
            color: #fde68a;
        }
        QPushButton {
            background-color: #1b2830;
            border: 1px solid #304450;
            border-radius: 5px;
            padding: 6px 11px;
            font-weight: 600;
        }
        QPushButton:hover:enabled { background-color: #22323c; }
        QPushButton:checked {
            background-color: #164e3f;
            border-color: #22c55e;
            color: #ecfdf5;
        }
        QPushButton#primaryButton {
            background-color: #175c4a;
            border-color: #1f7a62;
            color: #ecfdf5;
        }
        QPushButton#primaryButton:hover:enabled {
            background-color: #1c715b;
        }
        QPushButton:disabled {
            color: #5e7280;
            background-color: #131c21;
            border-color: #202d34;
        }
        QLineEdit, QSpinBox, QDoubleSpinBox, QComboBox {
            background-color: #0e1418;
            border: 1px solid #2e404b;
            border-radius: 5px;
            padding: 5px 8px;
            color: #e6eef4;
        }
        QSlider::groove:horizontal {
            background: #0e1418;
            border: 1px solid #2a3b45;
            height: 6px;
            border-radius: 3px;
        }
        QSlider::sub-page:horizontal {
            background: #1f7a62;
            border: 1px solid #1f7a62;
            height: 6px;
            border-radius: 3px;
        }
        QSlider::handle:horizontal {
            background: #22c55e;
            border: 1px solid #ecfdf5;
            width: 14px;
            height: 14px;
            margin: -5px 0;
            border-radius: 7px;
        }
        QSlider::handle:horizontal:hover {
            background: #4ade80;
        }
        QPlainTextEdit {
            background-color: #0b1013;
            border: 1px solid #24333b;
            border-radius: 5px;
            font-family: "DejaVu Sans Mono", monospace;
            font-size: 12px;
        }
        QTableWidget {
            background-color: #0b1013;
            alternate-background-color: #10171b;
            border: 1px solid #24333b;
            border-radius: 5px;
            gridline-color: #1e2b32;
        }
        QHeaderView::section {
            background-color: #162026;
            color: #a9becb;
            border: none;
            border-bottom: 1px solid #25343c;
            padding: 5px 8px;
            font-weight: 600;
        }
        QTabWidget::pane {
            border: 1px solid #25343c;
            border-radius: 6px;
            background-color: #141d22;
        }
        QTabBar::tab {
            background-color: #11191e;
            border: 1px solid #25343c;
            padding: 6px 12px;
            border-top-left-radius: 5px;
            border-top-right-radius: 5px;
        }
        QTabBar::tab:selected {
            background-color: #1b2830;
            color: #ffffff;
        }
    )"));
}

void IPhoneWindow::setChipTone(QLabel *label, const QString &text, const QString &tone) {
    label->setText(text);
    const QString color = colorForTone(tone);
    label->setStyleSheet(QStringLiteral("color: %1; border-color: %1;").arg(color));
}

void IPhoneWindow::setMeterState(QLabel *statusLabel, QLabel *valueLabel,
                                 const QString &status, const QString &tone,
                                 const QString &value, const QString &valueTone) {
    setChipTone(statusLabel, status, tone);
    valueLabel->setText(value);
    if (valueTone == QStringLiteral("warning")) {
        valueLabel->setStyleSheet(QStringLiteral("color: #f59e0b;"));
    } else if (valueTone == QStringLiteral("error")) {
        valueLabel->setStyleSheet(QStringLiteral("color: #ef4444;"));
    } else {
        valueLabel->setStyleSheet(QStringLiteral("color: #f4f8fb;"));
    }
}

bool IPhoneWindow::sendCommandObj(const QJsonObject &obj, bool showStatus) {
    const QByteArray payload = QJsonDocument(obj).toJson(QJsonDocument::Compact);
    char *detail = nullptr;
    const bool ok = iphone_bench_send_command_json(m_ctx, payload.constData(), &detail);
    QString msg;
    if (detail) {
        msg = QString::fromUtf8(detail);
        iphone_bench_free_string(detail);
    }
    if (!ok) {
        m_noticeBanner->setText(msg.isEmpty() ? QStringLiteral("Simulator command failed") : msg);
        m_noticeBanner->setVisible(true);
        if (showStatus) {
            m_footerStatus->setText(m_noticeBanner->text());
        }
    } else {
        m_noticeBanner->setVisible(false);
        if (showStatus && !msg.isEmpty()) {
            m_footerStatus->setText(msg);
        }
    }
    return ok;
}

void IPhoneWindow::togglePlugged() {
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), m_pluggedIn ? QStringLiteral("unplug") : QStringLiteral("plug"));
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::toggleInternet() {
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("set_internet"));
    cmd.insert(QStringLiteral("enabled"), !m_internetEnabled);
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::onBatterySliderChanged(int value) {
    if (m_syncingControls) return;
    m_syncingControls = true;
    m_batterySpin->setValue(value);
    m_syncingControls = false;
    m_lastBatteryInteractMs = QDateTime::currentMSecsSinceEpoch();
    m_pendingBattery = true;
    scheduleBatteryEmit();
}

void IPhoneWindow::onBatterySpinChanged(int value) {
    if (m_syncingControls) return;
    m_syncingControls = true;
    m_batterySlider->setValue(value);
    m_syncingControls = false;
    m_lastBatteryInteractMs = QDateTime::currentMSecsSinceEpoch();
    m_pendingBattery = true;
    scheduleBatteryEmit();
}

void IPhoneWindow::onChargingToggled(bool checked) {
    if (m_syncingControls) return;
    Q_UNUSED(checked);
    m_lastBatteryInteractMs = QDateTime::currentMSecsSinceEpoch();
    m_pendingBattery = true;
    flushBatteryControl();
}

void IPhoneWindow::scheduleBatteryEmit() {
    const qint64 now = QDateTime::currentMSecsSinceEpoch();
    if (now - m_lastBatteryEmitMs >= kBatteryEmitIntervalMs) {
        flushBatteryControl();
    } else if (!m_batteryTimer->isActive()) {
        m_batteryTimer->start();
    }
}

void IPhoneWindow::flushBatteryControl() {
    if (!m_pendingBattery) return;
    m_pendingBattery = false;
    m_lastBatteryEmitMs = QDateTime::currentMSecsSinceEpoch();
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("set_battery"));
    cmd.insert(QStringLiteral("percent"), m_batterySpin->value());
    cmd.insert(QStringLiteral("charging"), m_chargingCheck->isChecked());
    sendCommandObj(cmd);
}

void IPhoneWindow::applyNotifyPreset(int preset) {
    switch (preset) {
    case 0: // SMS
        m_notifTitle->setText(QStringLiteral("Alex"));
        m_notifMessage->setText(QStringLiteral("Grabbing coffee before the drive — need anything?"));
        m_notifAppId->setText(QStringLiteral("com.apple.MobileSMS"));
        m_notifCategory->setCurrentIndex(0);
        break;
    case 1: // Incoming Call
        m_notifTitle->setText(QStringLiteral("Jordan Rivera"));
        m_notifMessage->setText(QStringLiteral("Incoming FaceTime Audio call"));
        m_notifAppId->setText(QStringLiteral("com.apple.mobilephone"));
        m_notifCategory->setCurrentIndex(1);
        break;
    case 2: // Calendar
        m_notifTitle->setText(QStringLiteral("Starship Demo Drive"));
        m_notifMessage->setText(QStringLiteral("Starts in 10 minutes at Pier 27"));
        m_notifAppId->setText(QStringLiteral("com.apple.mobilecal"));
        m_notifCategory->setCurrentIndex(2);
        break;
    default: // Long MTU test
        m_notifTitle->setText(QStringLiteral("BLE ATT MTU Stress Test"));
        m_notifMessage->setText(QStringLiteral(
            "This ANCS notification payload intentionally exceeds twenty bytes so you can inspect real multi-packet BLE GATT fragmentation."));
        m_notifAppId->setText(QStringLiteral("com.apple.MobileSMS"));
        m_notifCategory->setCurrentIndex(0);
        break;
    }
}

void IPhoneWindow::sendNotification() {
    const QString title = m_notifTitle->text().trimmed();
    const QString message = m_notifMessage->text().trimmed();
    const QString appId = m_notifAppId->text().trimmed();
    const QString cat = m_notifCategory->currentData().toString();
    if (title.isEmpty()) {
        m_footerStatus->setText(QStringLiteral("Enter a notification title first"));
        return;
    }

    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("notify"));
    cmd.insert(QStringLiteral("app_id"), appId.isEmpty() ? QStringLiteral("com.apple.MobileSMS") : appId);
    cmd.insert(QStringLiteral("title"), title);
    cmd.insert(QStringLiteral("message"), message);
    cmd.insert(QStringLiteral("category"), cat);
    cmd.insert(QStringLiteral("positive_label"),
               cat == QStringLiteral("incoming_call") ? QStringLiteral("Answer") : QStringLiteral("Reply"));
    cmd.insert(QStringLiteral("negative_label"),
               cat == QStringLiteral("incoming_call") ? QStringLiteral("Decline") : QStringLiteral("Clear"));
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::onMapPresetChanged(int index) {
    constexpr int count = static_cast<int>(sizeof(kMapPresets) / sizeof(kMapPresets[0]));
    if (index < 0 || index >= count) return;
    const auto &p = kMapPresets[index];
    m_mapLatSpin->setValue(p.lat);
    m_mapLonSpin->setValue(p.lon);
    m_mapLabelEdit->setText(QString::fromUtf8(p.label));
}

void IPhoneWindow::sendMapHandoff() {
    const double lat = m_mapLatSpin->value();
    const double lon = m_mapLonSpin->value();
    const QString label = m_mapLabelEdit->text().trimmed().isEmpty()
                              ? QStringLiteral("Pinned Location")
                              : m_mapLabelEdit->text().trimmed();
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("send_map"));
    cmd.insert(QStringLiteral("lat"), lat);
    cmd.insert(QStringLiteral("lon"), lon);
    cmd.insert(QStringLiteral("label"), label);
    cmd.insert(QStringLiteral("raw_url"),
               QStringLiteral("https://maps.apple.com/?ll=%1,%2").arg(lat, 0, 'f', 5).arg(lon, 0, 'f', 5));
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::setAuthPolicy(const QString &policy) {
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("set_auth_policy"));
    cmd.insert(QStringLiteral("policy"), policy);
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::sendMediaAction(const QString &action) {
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("media"));
    cmd.insert(QStringLiteral("action"), action);
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::toggleGpsPause() {
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("gps_pause"));
    cmd.insert(QStringLiteral("paused"), !m_gpsPaused);
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::toggleGpsStale() {
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("gps_stale"));
    cmd.insert(QStringLiteral("stale"), !m_gpsStale);
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::toggleGpsDetach() {
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("gps_detach"));
    cmd.insert(QStringLiteral("detached"), !m_gpsDetached);
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::jumpGps() {
    QJsonObject cmd;
    cmd.insert(QStringLiteral("cmd"), QStringLiteral("gps_jump"));
    cmd.insert(QStringLiteral("lat"), m_gpsLatSpin->value());
    cmd.insert(QStringLiteral("lon"), m_gpsLonSpin->value());
    sendCommandObj(cmd);
    pollSnapshot();
}

void IPhoneWindow::jumpGpsToMapDest() {
    m_gpsLatSpin->setValue(m_mapLatSpin->value());
    m_gpsLonSpin->setValue(m_mapLonSpin->value());
    jumpGps();
}

void IPhoneWindow::onFilterChanged() {
    renderWireEvents();
}

void IPhoneWindow::onFreezeToggled(bool checked) {
    m_wireFrozen = checked;
    if (m_wireFrozen) {
        m_frozenWire = m_liveWire;
        m_wireFreezeBtn->setText(QStringLiteral("Frozen"));
    } else {
        m_wireFreezeBtn->setText(QStringLiteral("Freeze"));
    }
    renderWireEvents();
}

void IPhoneWindow::wireSelectionChanged() {
    const int row = m_wireTable->currentRow();
    if (row < 0) return;
    auto *item = m_wireTable->item(row, 0);
    if (!item) return;
    const qint64 id = item->data(Qt::UserRole).toLongLong();
    m_selectedWireId = id;

    const auto &source = m_wireFrozen ? m_frozenWire : m_liveWire;
    for (const auto &ev : source) {
        if (ev.id == id) {
            m_wireDetailTitle->setText(
                QStringLiteral("[%1] %2 — %3").arg(ev.protocol, ev.direction, ev.summary));
            m_wireDetailSize->setText(QStringLiteral("%1 bytes").arg(ev.size));
            m_wirePayloadView->setPlainText(ev.payload);
            return;
        }
    }
}

void IPhoneWindow::pollSnapshot() {
    char *raw = iphone_bench_poll_snapshot_json(m_ctx);
    if (!raw) return;
    const QByteArray bytes(raw);
    iphone_bench_free_string(raw);

    QJsonParseError parseErr;
    const QJsonDocument doc = QJsonDocument::fromJson(bytes, &parseErr);
    if (parseErr.error != QJsonParseError::NoError || !doc.isObject()) return;
    const QJsonObject root = doc.object();

    const QString deviceName = root.value(QStringLiteral("device_name")).toString();
    const bool pluggedIn = root.value(QStringLiteral("plugged_in")).toBool();
    const bool usbTunnel = root.value(QStringLiteral("usb_tunnel_connected")).toBool();
    const bool bleConnected = root.value(QStringLiteral("ble_connected")).toBool();
    const bool internetEnabled = root.value(QStringLiteral("internet_enabled")).toBool();
    const bool internetActive = root.value(QStringLiteral("internet_active")).toBool();
    const QString internetBackend = root.value(QStringLiteral("internet_backend")).toString();
    const QString internetDetail = root.value(QStringLiteral("internet_detail")).toString();
    const int batteryPct = root.value(QStringLiteral("battery_percent")).toInt();
    const bool charging = root.value(QStringLiteral("battery_charging")).toBool();
    const QString authPolicy = root.value(QStringLiteral("auth_policy")).toString();
    const QString mediaStatus = root.value(QStringLiteral("media_status")).toString();
    const QString mediaTitle = root.value(QStringLiteral("media_title")).toString();
    const QString mediaArtist = root.value(QStringLiteral("media_artist")).toString();
    const qint64 mediaPosMs = root.value(QStringLiteral("media_position_ms")).toInteger();
    const qint64 mediaDurMs = root.value(QStringLiteral("media_duration_ms")).toInteger();
    const bool gpsPaused = root.value(QStringLiteral("gps_paused")).toBool();
    const bool gpsStale = root.value(QStringLiteral("gps_stale")).toBool();
    const bool gpsDetached = root.value(QStringLiteral("gps_detached")).toBool();
    const double gpsLat = root.value(QStringLiteral("gps_lat")).toDouble();
    const double gpsLon = root.value(QStringLiteral("gps_lon")).toDouble();
    const double gpsSpeedMps = root.value(QStringLiteral("gps_speed_mps")).toDouble();
    const double gpsHeading = root.value(QStringLiteral("gps_heading_deg")).toDouble();
    const QJsonArray notifs = root.value(QStringLiteral("notifications")).toArray();

    m_pluggedIn = pluggedIn;
    m_internetEnabled = internetEnabled;
    m_gpsPaused = gpsPaused;
    m_gpsStale = gpsStale;
    m_gpsDetached = gpsDetached;

    // Header chips
    if (!pluggedIn) {
        setChipTone(m_usbChip, QStringLiteral("USB Unplugged"), QStringLiteral("neutral"));
    } else if (usbTunnel) {
        setChipTone(m_usbChip, QStringLiteral("USB Companion Active"), QStringLiteral("good"));
    } else {
        setChipTone(m_usbChip, QStringLiteral("USB Plugged (waiting)"), QStringLiteral("warning"));
    }

    if (bleConnected) {
        setChipTone(m_bleChip, QStringLiteral("BLE Connected"), QStringLiteral("good"));
    } else {
        setChipTone(m_bleChip, QStringLiteral("BLE Disconnected"), QStringLiteral("neutral"));
    }

    if (!pluggedIn || !internetEnabled) {
        setChipTone(m_netChip, QStringLiteral("Internet Off"), QStringLiteral("neutral"));
    } else if (internetActive) {
        setChipTone(m_netChip, QStringLiteral("Internet Online"), QStringLiteral("good"));
    } else {
        setChipTone(m_netChip, QStringLiteral("Internet (No Target)"), QStringLiteral("warning"));
    }

    if (gpsDetached) {
        setChipTone(m_gnssChip, QStringLiteral("GNSS Detached"), QStringLiteral("error"));
    } else if (gpsStale) {
        setChipTone(m_gnssChip, QStringLiteral("GNSS Stale (V)"), QStringLiteral("warning"));
    } else if (gpsPaused) {
        setChipTone(m_gnssChip, QStringLiteral("GNSS Held"), QStringLiteral("info"));
    } else {
        setChipTone(m_gnssChip, QStringLiteral("GNSS 3D Fix"), QStringLiteral("good"));
    }

    // Telemetry Meter Cards
    const QString batText = charging
                                ? QStringLiteral("%1% ⚡").arg(batteryPct)
                                : QStringLiteral("%1%").arg(batteryPct);
    const QString batBadge = !pluggedIn ? QStringLiteral("Unplugged")
                             : charging ? QStringLiteral("Charging")
                                        : QStringLiteral("Battery");
    const QString batTone = !pluggedIn ? QStringLiteral("neutral")
                            : batteryPct <= 15 ? QStringLiteral("error")
                            : charging ? QStringLiteral("good")
                                       : QStringLiteral("warning");
    setMeterState(m_batteryStatus, m_batteryValue, batBadge, batTone, batText,
                  batteryPct <= 15 ? QStringLiteral("error") : QString());

    const QString mediaBadge = mediaStatus.isEmpty() ? QStringLiteral("Stopped") : mediaStatus;
    const QString mediaTone = (mediaBadge == QStringLiteral("playing")) ? QStringLiteral("good")
                              : (mediaBadge == QStringLiteral("paused")) ? QStringLiteral("warning")
                                                                         : QStringLiteral("neutral");
    setMeterState(m_mediaStatus, m_mediaValue,
                  mediaBadge.left(1).toUpper() + mediaBadge.mid(1),
                  mediaTone,
                  mediaTitle.isEmpty() ? QStringLiteral("—") : mediaTitle);
    m_mediaTrackDetail->setText(
        QStringLiteral("%1 — %2  ·  %3 / %4")
            .arg(mediaTitle, mediaArtist, formatMmSs(mediaPosMs), formatMmSs(mediaDurMs)));

    setMeterState(m_ancsStatus, m_ancsValue,
                  bleConnected ? QStringLiteral("GATT Live") : QStringLiteral("Offline"),
                  bleConnected ? QStringLiteral("good") : QStringLiteral("neutral"),
                  QStringLiteral("%1 active").arg(notifs.size()));

    const QString gnssVal = gpsDetached
                                ? QStringLiteral("Detached")
                                : QStringLiteral("%1, %2")
                                      .arg(gpsLat, 0, 'f', 4)
                                      .arg(gpsLon, 0, 'f', 4);
    const QString gnssBadge = gpsDetached ? QStringLiteral("No PTY")
                              : gpsStale  ? QStringLiteral("Stale (V)")
                              : gpsPaused ? QStringLiteral("Paused")
                                          : QStringLiteral("%1 km/h · %2°")
                                                .arg(gpsSpeedMps * 3.6, 0, 'f', 0)
                                                .arg(gpsHeading, 0, 'f', 0);
    const QString gnssTone = gpsDetached ? QStringLiteral("error")
                             : gpsStale  ? QStringLiteral("warning")
                             : gpsPaused ? QStringLiteral("info")
                                         : QStringLiteral("good");
    setMeterState(m_gnssStatus, m_gnssValue, gnssBadge, gnssTone, gnssVal,
                  gpsDetached ? QStringLiteral("error") : (gpsStale ? QStringLiteral("warning") : QString()));

    // Sync controls safely
    m_syncingControls = true;
    m_deviceNameLabel->setText(deviceName.isEmpty() ? QStringLiteral("iPhone 16 Pro (Sim)") : deviceName);
    m_plugBtn->setText(pluggedIn ? QStringLiteral("Unplug iPhone") : QStringLiteral("Plug In iPhone"));
    m_plugBtn->setObjectName(pluggedIn ? QString() : QStringLiteral("primaryButton"));
    m_plugBtn->style()->unpolish(m_plugBtn);
    m_plugBtn->style()->polish(m_plugBtn);

    m_internetBtn->setChecked(internetEnabled && pluggedIn);
    m_internetBtn->setEnabled(pluggedIn);
    m_internetBtn->setText(
        !pluggedIn ? QStringLiteral("Internet: Unplugged")
        : internetEnabled ? QStringLiteral("Internet: ON")
                          : QStringLiteral("Internet: OFF"));
    m_internetDetailLabel->setText(
        QStringLiteral("WAN Tether [%1]: %2").arg(internetBackend, internetDetail));

    const qint64 nowMs = QDateTime::currentMSecsSinceEpoch();
    if (!m_pendingBattery && !m_batterySlider->isSliderDown()
        && (nowMs - m_lastBatteryInteractMs > kSliderSyncGraceMs)) {
        m_batterySlider->setValue(batteryPct);
        m_batterySpin->setValue(batteryPct);
        m_chargingCheck->setChecked(charging);
    }

    m_authApproveBtn->setChecked(authPolicy == QStringLiteral("approve"));
    m_authDenyBtn->setChecked(authPolicy == QStringLiteral("deny"));

    m_gpsPauseBtn->setChecked(gpsPaused);
    m_gpsPauseBtn->setText(gpsPaused ? QStringLiteral("Resume Route") : QStringLiteral("Pause Route"));
    m_gpsStaleBtn->setChecked(gpsStale);
    m_gpsDetachBtn->setChecked(gpsDetached);
    m_gpsDetachBtn->setText(gpsDetached ? QStringLiteral("Attach PTY") : QStringLiteral("Detach PTY"));
    m_syncingControls = false;

    m_sendNotifBtn->setEnabled(bleConnected);
    m_sendMapBtn->setEnabled(pluggedIn);

    // Endpoints view
    const QString gnssTty = root.value(QStringLiteral("gnss_tty")).toString();
    const QString usbmuxdSock = root.value(QStringLiteral("usbmuxd_sock")).toString();
    const QString bluezBus = root.value(QStringLiteral("bluez_bus")).toString();
    const QString controlSock = root.value(QStringLiteral("control_sock")).toString();
    const QString qemuMonSock = root.value(QStringLiteral("qemu_mon_sock")).toString();
    const QString endpointsText = QStringLiteral(
        "STARSHIP_GNSS_DEVICE=%1\n"
        "USBMUXD_SOCKET_ADDRESS=UNIX:%2\n"
        "STARSHIP_BLUEZ_BUS=%3\n"
        "STARSHIP_QEMU_MON_SOCK=%4\n"
        "CONTROL_SOCKET=%5")
                                      .arg(gnssTty, usbmuxdSock, bluezBus, qemuMonSock, controlSock);
    if (m_endpointsView->toPlainText() != endpointsText) {
        m_endpointsView->setPlainText(endpointsText);
        m_footerDir->setText(QFileInfo(controlSock).absolutePath());
    }

    // Active notifications table
    renderNotifications(notifs);

    // Wire events ring buffer
    const qint64 wireRev = root.value(QStringLiteral("wire_revision")).toInteger(-1);
    if (wireRev != m_lastWireRevision) {
        m_lastWireRevision = wireRev;
        m_liveWire.clear();
        const QJsonArray evArr = root.value(QStringLiteral("wire_events")).toArray();
        m_liveWire.reserve(evArr.size());
        for (const auto &v : evArr) {
            const QJsonObject o = v.toObject();
            WireItem item;
            item.id = o.value(QStringLiteral("id")).toInteger();
            item.timeSecs = o.value(QStringLiteral("time_secs")).toDouble();
            item.protocol = o.value(QStringLiteral("protocol")).toString();
            item.direction = o.value(QStringLiteral("direction")).toString();
            item.summary = o.value(QStringLiteral("summary")).toString();
            item.payload = o.value(QStringLiteral("payload")).toString();
            item.size = o.value(QStringLiteral("size")).toInt();
            m_liveWire.append(item);
        }
        if (!m_wireFrozen) {
            renderWireEvents();
        }
    }
}

void IPhoneWindow::renderNotifications(const QJsonArray &notifs) {
    const QString sig = QString::fromUtf8(QJsonDocument(notifs).toJson(QJsonDocument::Compact));
    if (sig == m_lastNotifSig) return;
    m_lastNotifSig = sig;

    m_notifTable->setUpdatesEnabled(false);
    m_notifTable->setRowCount(notifs.size());
    for (int row = 0; row < notifs.size(); ++row) {
        const QJsonObject n = notifs.at(row).toObject();
        auto setCell = [&](int col, const QString &text) {
            auto *item = m_notifTable->item(row, col);
            if (!item) {
                item = new QTableWidgetItem();
                m_notifTable->setItem(row, col, item);
            }
            item->setText(text);
        };
        setCell(0, QString::number(n.value(QStringLiteral("uid")).toInt()));
        setCell(1, n.value(QStringLiteral("app_name")).toString());
        setCell(2, n.value(QStringLiteral("category")).toString());
        setCell(3, n.value(QStringLiteral("title")).toString());
        setCell(4, n.value(QStringLiteral("message")).toString());
    }
    m_notifTable->setUpdatesEnabled(true);
}

void IPhoneWindow::renderWireEvents() {
    const auto &source = m_wireFrozen ? m_frozenWire : m_liveWire;
    const QString filter = m_wireFilterCombo->currentData().toString();

    QList<WireItem> visible;
    visible.reserve(source.size());
    for (const auto &ev : source) {
        if (filter == QStringLiteral("ALL") || ev.protocol == filter) {
            visible.append(ev);
        }
    }

    m_wireCountLabel->setText(QStringLiteral("%1 frames").arg(visible.size()));

    // Show newest 150 frames, newest at top
    const qsizetype startIdx = visible.size() > 150 ? visible.size() - 150 : 0;
    QList<WireItem> shown;
    shown.reserve(visible.size() - startIdx);
    for (qsizetype i = visible.size() - 1; i >= startIdx; --i) {
        shown.append(visible.at(i));
    }

    m_wireTable->setUpdatesEnabled(false);
    m_wireTable->blockSignals(true);
    m_wireTable->setRowCount(shown.size());
    int selectedRow = -1;
    for (int row = 0; row < shown.size(); ++row) {
        const auto &ev = shown.at(row);
        if (ev.id == m_selectedWireId) {
            selectedRow = row;
        }
        auto setCell = [&](int col, const QString &text, const QColor *fg = nullptr,
                           const QVariant *userRole = nullptr) {
            auto *item = m_wireTable->item(row, col);
            if (!item) {
                item = new QTableWidgetItem();
                m_wireTable->setItem(row, col, item);
            }
            item->setText(text);
            if (fg) {
                item->setForeground(*fg);
            } else {
                item->setForeground(QColor(QStringLiteral("#e6eef4")));
            }
            if (userRole) {
                item->setData(Qt::UserRole, *userRole);
            }
        };

        const QVariant idVar(ev.id);
        const QColor protoColor = colorForProtocol(ev.protocol);
        const QColor dirColor(ev.direction.startsWith(QStringLiteral("CAR"))
                                  ? QStringLiteral("#38bdf8")
                                  : QStringLiteral("#94a3b8"));
        setCell(0, QStringLiteral("+%1s").arg(ev.timeSecs, 0, 'f', 2), nullptr, &idVar);
        setCell(1, ev.protocol, &protoColor);
        setCell(2, ev.direction, &dirColor);
        setCell(3, QString::number(ev.size));
        setCell(4, ev.summary);
    }

    if (selectedRow >= 0) {
        m_wireTable->selectRow(selectedRow);
    } else if (!shown.isEmpty() && m_selectedWireId < 0) {
        m_wireTable->selectRow(0);
    } else if (shown.isEmpty()) {
        m_selectedWireId = -1;
        m_wireDetailTitle->setText(QStringLiteral("No matching wire frames"));
        m_wireDetailSize->clear();
        m_wirePayloadView->clear();
    }

    m_wireTable->blockSignals(false);
    m_wireTable->setUpdatesEnabled(true);
    if (m_wireTable->currentRow() >= 0) {
        wireSelectionChanged();
    }
}

extern "C" int iphone_bench_run_qt(int argc, char **argv, void *ctx) {
    QApplication app(argc, argv);
    app.setApplicationName(QStringLiteral("iPhone Bench"));
    IPhoneWindow window(ctx);
    window.show();
    return app.exec();
}
