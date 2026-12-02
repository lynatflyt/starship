#include "bench_window.hpp"
#include "bench_bridge.h"

#include <QAbstractItemView>
#include <QApplication>
#include <QCheckBox>
#include <QColor>
#include <QComboBox>
#include <QDateTime>
#include <QDoubleSpinBox>
#include <QFrame>
#include <QGridLayout>
#include <QGroupBox>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLabel>
#include <QLocale>
#include <QPlainTextEdit>
#include <QPushButton>
#include <QScrollArea>
#include <QSlider>
#include <QSpinBox>
#include <QSplitter>
#include <QStatusBar>
#include <QTabWidget>
#include <QTableWidget>
#include <QTableWidgetItem>
#include <QTimer>
#include <QVBoxLayout>
#include <QWidget>
#include <QtGlobal>

namespace {

constexpr int kSpeedSliderMaxTenths = 2400; // 0.0 .. 240.0 km/h
constexpr int kRpmSliderMax = 8000;         // 0 .. 8000 rpm
constexpr int kDriveEmitIntervalMs = 25;    // ~40 Hz live telemetry cadence (~115200 8N1 serial budget)
constexpr int kUiPollIntervalMs = 33;       // ~30 Hz UI refresh
constexpr qint64 kSliderSyncGraceMs = 250;

QString jsonColorForTone(const QString &tone) {
    if (tone == QStringLiteral("good")) return QStringLiteral("#22c55e");
    if (tone == QStringLiteral("warning")) return QStringLiteral("#f59e0b");
    if (tone == QStringLiteral("error")) return QStringLiteral("#ef4444");
    return QStringLiteral("#9fb0bd");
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
    auto *statusLabel = new QLabel(QStringLiteral("Unavailable"));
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

QHBoxLayout *makeScaleLegend(const QString &left, const QString &mid, const QString &right) {
    auto *row = new QHBoxLayout();
    row->setContentsMargins(2, 0, 2, 0);
    auto *l = new QLabel(left);
    auto *m = new QLabel(mid);
    auto *r = new QLabel(right);
    l->setObjectName(QStringLiteral("scaleLabel"));
    m->setObjectName(QStringLiteral("scaleLabel"));
    r->setObjectName(QStringLiteral("scaleLabel"));
    row->addWidget(l);
    row->addStretch();
    row->addWidget(m);
    row->addStretch();
    row->addWidget(r);
    return row;
}

} // namespace

BenchWindow::BenchWindow(void *ctx, QWidget *parent)
    : QMainWindow(parent), m_ctx(ctx) {
    setWindowTitle(QStringLiteral("ProtoStar Bench — Starship Adapter Visualizer"));
    resize(1340, 860);
    applyTheme();

    auto *central = new QWidget(this);
    auto *root = new QVBoxLayout(central);
    root->setContentsMargins(14, 12, 14, 8);
    root->setSpacing(10);

    // Header bar
    auto *header = new QHBoxLayout();
    auto *titleBox = new QVBoxLayout();
    titleBox->setSpacing(2);
    auto *title = new QLabel(QStringLiteral("ProtoStar Bench"));
    title->setObjectName(QStringLiteral("brandTitle"));
    auto *subtitle = new QLabel(QStringLiteral("ProtoStar 1.0 · Rust (protostar-types) + Qt 6"));
    subtitle->setObjectName(QStringLiteral("subtle"));
    titleBox->addWidget(title);
    titleBox->addWidget(subtitle);

    auto *protoChip = new QLabel(QStringLiteral("PROTOSTAR 1.0"));
    protoChip->setObjectName(QStringLiteral("chip"));
    m_receiverChip = new QLabel(QStringLiteral("Receiver"));
    m_receiverChip->setObjectName(QStringLiteral("chip"));
    m_sessionChip = new QLabel(QStringLiteral("Waiting for vehicled"));
    m_sessionChip->setObjectName(QStringLiteral("chip"));
    m_sourceChip = new QLabel(QStringLiteral("Source unavailable"));
    m_sourceChip->setObjectName(QStringLiteral("chip"));

    header->addLayout(titleBox);
    header->addStretch();
    header->addWidget(protoChip);
    header->addWidget(m_receiverChip);
    header->addWidget(m_sessionChip);
    header->addWidget(m_sourceChip);
    root->addLayout(header);

    // Notice banner (hidden unless error/warning)
    m_noticeBanner = new QLabel();
    m_noticeBanner->setObjectName(QStringLiteral("noticeBanner"));
    m_noticeBanner->setWordWrap(true);
    m_noticeBanner->setVisible(false);
    root->addWidget(m_noticeBanner);

    // Cluster readings panel
    auto *clusterGroup = new QGroupBox(QStringLiteral("Cluster Readings"));
    auto *clusterLayout = new QVBoxLayout(clusterGroup);
    clusterLayout->setSpacing(10);

    auto *clusterHead = new QHBoxLayout();
    m_receiverDesc = new QLabel(QStringLiteral("Waiting for vehicle receiver"));
    m_receiverDesc->setObjectName(QStringLiteral("subtle"));
    m_adapterLabel = new QLabel(QStringLiteral("Waiting for manifest"));
    m_adapterLabel->setObjectName(QStringLiteral("subtle"));
    clusterHead->addWidget(m_receiverDesc);
    clusterHead->addStretch();
    clusterHead->addWidget(m_adapterLabel);
    clusterLayout->addLayout(clusterHead);

    auto *metersRow = new QHBoxLayout();
    metersRow->setSpacing(10);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Vehicle speed"), QStringLiteral("vehicle.speed"), &m_speedStatus, &m_speedValue), 1);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Driver door"), QStringLiteral("doors.driver.ajar"), &m_doorStatus, &m_doorValue), 1);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Engine speed"), QStringLiteral("engine.rpm"), &m_rpmStatus, &m_rpmValue), 1);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Driver lock"), QStringLiteral("doors.driver.locked"), &m_lockStatus, &m_lockValue), 1);
    clusterLayout->addLayout(metersRow);
    root->addWidget(clusterGroup);

    // Main horizontal splitter: Controls | Wire Monitor & Logs
    auto *mainSplit = new QSplitter(Qt::Horizontal, central);
    mainSplit->setChildrenCollapsible(false);

    // Left: Adapter controls inside scroll area
    auto *controlsScroll = new QScrollArea(mainSplit);
    controlsScroll->setWidgetResizable(true);
    controlsScroll->setFrameShape(QFrame::NoFrame);
    controlsScroll->setMinimumWidth(330);
    controlsScroll->setMaximumWidth(440);

    auto *controlsGroup = new QGroupBox(QStringLiteral("Adapter Controls"));
    auto *ctrlLayout = new QVBoxLayout(controlsGroup);
    ctrlLayout->setSpacing(8);

    // Speed + live gas/brake slider
    auto *speedLabel = new QLabel(QStringLiteral("Speed · Gas / Brakes (km/h)"));
    auto *speedRow = new QHBoxLayout();
    m_speedSpin = new QDoubleSpinBox();
    m_speedSpin->setRange(0.0, 655.35);
    m_speedSpin->setDecimals(2);
    m_speedSpin->setSingleStep(1.0);
    m_sendSpeedBtn = new QPushButton(QStringLiteral("Set speed"));
    m_sendSpeedBtn->setObjectName(QStringLiteral("primaryButton"));
    speedRow->addWidget(m_speedSpin, 1);
    speedRow->addWidget(m_sendSpeedBtn);
    m_speedSlider = new QSlider(Qt::Horizontal);
    m_speedSlider->setRange(0, kSpeedSliderMaxTenths);
    m_speedSlider->setSingleStep(10);
    m_speedSlider->setPageStep(100);
    m_speedSlider->setTickPosition(QSlider::TicksBelow);
    m_speedSlider->setTickInterval(400);
    m_speedSlider->setToolTip(QStringLiteral("Drag to emit live speed changes (0–240 km/h, ~40 Hz, 115200 8N1 serial pacing)"));
    ctrlLayout->addWidget(speedLabel);
    ctrlLayout->addLayout(speedRow);
    ctrlLayout->addWidget(m_speedSlider);
    ctrlLayout->addLayout(makeScaleLegend(QStringLiteral("0"), QStringLiteral("120"), QStringLiteral("240 km/h")));

    // RPM + live rev slider
    auto *rpmLabel = new QLabel(QStringLiteral("Engine speed · Revs (rpm)"));
    auto *rpmRow = new QHBoxLayout();
    m_rpmSpin = new QSpinBox();
    m_rpmSpin->setRange(0, 65535);
    m_rpmSpin->setSingleStep(100);
    m_sendRpmBtn = new QPushButton(QStringLiteral("Set RPM"));
    m_sendRpmBtn->setObjectName(QStringLiteral("primaryButton"));
    rpmRow->addWidget(m_rpmSpin, 1);
    rpmRow->addWidget(m_sendRpmBtn);
    m_rpmSlider = new QSlider(Qt::Horizontal);
    m_rpmSlider->setRange(0, kRpmSliderMax);
    m_rpmSlider->setSingleStep(100);
    m_rpmSlider->setPageStep(500);
    m_rpmSlider->setTickPosition(QSlider::TicksBelow);
    m_rpmSlider->setTickInterval(1000);
    m_rpmSlider->setToolTip(QStringLiteral("Drag to emit live RPM changes (0–8000 rpm, ~40 Hz, 115200 8N1 serial pacing)"));
    ctrlLayout->addWidget(rpmLabel);
    ctrlLayout->addLayout(rpmRow);
    ctrlLayout->addWidget(m_rpmSlider);
    ctrlLayout->addLayout(makeScaleLegend(QStringLiteral("0"), QStringLiteral("4000"), QStringLiteral("8000 rpm")));

    auto *driveNote = new QLabel(QStringLiteral("Sliders stream live at ~40 Hz over 115200 8N1 serial."));
    driveNote->setObjectName(QStringLiteral("scaleLabel"));
    ctrlLayout->addWidget(driveNote);

    // Driver door segmented buttons
    ctrlLayout->addWidget(new QLabel(QStringLiteral("Driver door")));
    auto *doorRow = new QHBoxLayout();
    m_doorOpenBtn = new QPushButton(QStringLiteral("Open"));
    m_doorClosedBtn = new QPushButton(QStringLiteral("Closed"));
    m_doorOpenBtn->setCheckable(true);
    m_doorClosedBtn->setCheckable(true);
    doorRow->addWidget(m_doorOpenBtn);
    doorRow->addWidget(m_doorClosedBtn);
    ctrlLayout->addLayout(doorRow);

    // Driver lock segmented buttons
    ctrlLayout->addWidget(new QLabel(QStringLiteral("Driver lock")));
    auto *lockRow = new QHBoxLayout();
    m_lockLockedBtn = new QPushButton(QStringLiteral("Locked"));
    m_lockUnlockedBtn = new QPushButton(QStringLiteral("Unlocked"));
    m_lockLockedBtn->setCheckable(true);
    m_lockUnlockedBtn->setCheckable(true);
    lockRow->addWidget(m_lockLockedBtn);
    lockRow->addWidget(m_lockUnlockedBtn);
    ctrlLayout->addLayout(lockRow);

    // Switches
    m_periodicCheck = new QCheckBox(QStringLiteral("Periodic speed (every 200 ms)"));
    m_sourceReadyCheck = new QCheckBox(QStringLiteral("Vehicle source ready (SOURCE_STATUS)"));
    m_linkUpCheck = new QCheckBox(QStringLiteral("Serial traffic (uncheck for timeout)"));
    m_fragmentCheck = new QCheckBox(QStringLiteral("Fragment writes (32-byte chunks)"));
    ctrlLayout->addWidget(m_periodicCheck);
    ctrlLayout->addWidget(m_sourceReadyCheck);
    ctrlLayout->addWidget(m_linkUpCheck);
    ctrlLayout->addWidget(m_fragmentCheck);

    // Tools row
    auto *toolsRow = new QHBoxLayout();
    m_heartbeatBtn = new QPushButton(QStringLiteral("Send heartbeat"));
    m_attachBtn = new QPushButton(QStringLiteral("Detach PTY"));
    toolsRow->addWidget(m_heartbeatBtn);
    toolsRow->addWidget(m_attachBtn);
    ctrlLayout->addLayout(toolsRow);

    // Fault injection
    ctrlLayout->addWidget(new QLabel(QStringLiteral("Inject a fault")));
    auto *faultRow = new QHBoxLayout();
    m_faultCombo = new QComboBox();
    m_faultCombo->addItem(QStringLiteral("Bad CRC"), QStringLiteral("crc"));
    m_faultCombo->addItem(QStringLiteral("Sequence gap"), QStringLiteral("gap"));
    m_faultCombo->addItem(QStringLiteral("Invalid boolean"), QStringLiteral("payload"));
    m_faultCombo->addItem(QStringLiteral("Oversized record"), QStringLiteral("oversize"));
    m_injectBtn = new QPushButton(QStringLiteral("Inject"));
    faultRow->addWidget(m_faultCombo, 1);
    faultRow->addWidget(m_injectBtn);
    ctrlLayout->addLayout(faultRow);

    m_feedbackLabel = new QLabel();
    m_feedbackLabel->setObjectName(QStringLiteral("subtle"));
    m_feedbackLabel->setWordWrap(true);
    ctrlLayout->addWidget(m_feedbackLabel);
    ctrlLayout->addStretch();

    controlsScroll->setWidget(controlsGroup);

    // Right: Vertical splitter for Wire Monitor and Tabs
    auto *rightSplit = new QSplitter(Qt::Vertical, mainSplit);
    rightSplit->setChildrenCollapsible(false);

    auto *wireGroup = new QGroupBox(QStringLiteral("Wire Monitor (COBS · CRC-16 · 115200 8N1)"));
    auto *wireLayout = new QVBoxLayout(wireGroup);
    wireLayout->setSpacing(8);

    auto *wireToolbar = new QHBoxLayout();
    m_filterCombo = new QComboBox();
    m_filterCombo->addItem(QStringLiteral("All packets"), QStringLiteral("all"));
    m_filterCombo->addItem(QStringLiteral("Session & faults"), QStringLiteral("session"));
    m_filterCombo->addItem(QStringLiteral("Observations"), QStringLiteral("OBSERVATION"));
    m_filterCombo->addItem(QStringLiteral("Heartbeats"), QStringLiteral("HEARTBEAT"));
    m_freezeBtn = new QPushButton(QStringLiteral("Freeze"));
    m_freezeBtn->setCheckable(true);
    wireToolbar->addStretch();
    wireToolbar->addWidget(m_filterCombo);
    wireToolbar->addWidget(m_freezeBtn);
    wireLayout->addLayout(wireToolbar);

    m_packetTable = new QTableWidget(0, 6);
    m_packetTable->setHorizontalHeaderLabels({
        QStringLiteral("Time"),
        QStringLiteral("Direction"),
        QStringLiteral("Packet"),
        QStringLiteral("Seq"),
        QStringLiteral("CRC"),
        QStringLiteral("Detail"),
    });
    m_packetTable->setSelectionBehavior(QAbstractItemView::SelectRows);
    m_packetTable->setSelectionMode(QAbstractItemView::SingleSelection);
    m_packetTable->setEditTriggers(QAbstractItemView::NoEditTriggers);
    m_packetTable->verticalHeader()->setVisible(false);
    m_packetTable->horizontalHeader()->setStretchLastSection(true);
    m_packetTable->setColumnWidth(0, 80);
    m_packetTable->setColumnWidth(1, 130);
    m_packetTable->setColumnWidth(2, 130);
    m_packetTable->setColumnWidth(3, 60);
    m_packetTable->setColumnWidth(4, 60);
    wireLayout->addWidget(m_packetTable, 1);

    auto *hexHead = new QHBoxLayout();
    m_packetTitle = new QLabel(QStringLiteral("Packet bytes"));
    m_packetTitle->setObjectName(QStringLiteral("meterTitle"));
    m_packetSize = new QLabel();
    m_packetSize->setObjectName(QStringLiteral("subtle"));
    hexHead->addWidget(m_packetTitle);
    hexHead->addStretch();
    hexHead->addWidget(m_packetSize);
    wireLayout->addLayout(hexHead);

    m_packetHex = new QPlainTextEdit();
    m_packetHex->setReadOnly(true);
    m_packetHex->setMaximumHeight(92);
    m_packetHex->setPlaceholderText(QStringLiteral("Select a packet to inspect its captured COBS wire bytes."));
    wireLayout->addWidget(m_packetHex);

    auto *tabs = new QTabWidget(rightSplit);
    m_manifestView = new QPlainTextEdit();
    m_manifestView->setReadOnly(true);
    m_logsView = new QPlainTextEdit();
    m_logsView->setReadOnly(true);
    m_logsView->setPlaceholderText(QStringLiteral("Waiting for receiver diagnostics."));
    tabs->addTab(m_manifestView, QStringLiteral("Adapter Manifest (sim.basic)"));
    tabs->addTab(m_logsView, QStringLiteral("Receiver Log"));

    rightSplit->addWidget(wireGroup);
    rightSplit->addWidget(tabs);
    rightSplit->setStretchFactor(0, 3);
    rightSplit->setStretchFactor(1, 2);

    mainSplit->addWidget(controlsScroll);
    mainSplit->addWidget(rightSplit);
    mainSplit->setStretchFactor(0, 0);
    mainSplit->setStretchFactor(1, 1);
    root->addWidget(mainSplit, 1);

    setCentralWidget(central);

    m_footerEndpoint = new QLabel(QStringLiteral("Initializing endpoint…"));
    m_footerEndpoint->setObjectName(QStringLiteral("subtle"));
    statusBar()->addWidget(m_footerEndpoint, 1);

    // Wire up signals
    m_driveTimer = new QTimer(this);
    m_driveTimer->setInterval(kDriveEmitIntervalMs);
    connect(m_driveTimer, &QTimer::timeout, this, &BenchWindow::flushDriveControls);

    connect(m_speedSpin, &QDoubleSpinBox::valueChanged, this, [this](double val) {
        if (m_syncingControls) return;
        m_speedEdited = true;
        m_syncingControls = true;
        m_speedSlider->setValue(qBound(0, static_cast<int>(qRound(val * 10.0)), kSpeedSliderMaxTenths));
        m_syncingControls = false;
    });
    connect(m_rpmSpin, &QSpinBox::valueChanged, this, [this](int val) {
        if (m_syncingControls) return;
        m_rpmEdited = true;
        m_syncingControls = true;
        m_rpmSlider->setValue(qBound(0, val, kRpmSliderMax));
        m_syncingControls = false;
    });

    connect(m_speedSlider, &QSlider::valueChanged, this, [this](int raw) {
        if (m_syncingControls) return;
        const double kmh = static_cast<double>(raw) / 10.0;
        m_syncingControls = true;
        m_speedSpin->setValue(kmh);
        m_syncingControls = false;
        m_speedEdited = false;
        m_liveSpeedValue = kmh;
        m_pendingLiveSpeed = true;
        m_lastSpeedSliderMs = QDateTime::currentMSecsSinceEpoch();
        scheduleDriveEmit();
    });
    connect(m_speedSlider, &QSlider::sliderReleased, this, [this]() {
        m_lastSpeedSliderMs = QDateTime::currentMSecsSinceEpoch();
        if (m_pendingLiveSpeed) {
            scheduleDriveEmit();
        }
    });

    connect(m_rpmSlider, &QSlider::valueChanged, this, [this](int rpm) {
        if (m_syncingControls) return;
        m_syncingControls = true;
        m_rpmSpin->setValue(rpm);
        m_syncingControls = false;
        m_rpmEdited = false;
        m_liveRpmValue = rpm;
        m_pendingLiveRpm = true;
        m_lastRpmSliderMs = QDateTime::currentMSecsSinceEpoch();
        scheduleDriveEmit();
    });
    connect(m_rpmSlider, &QSlider::sliderReleased, this, [this]() {
        m_lastRpmSliderMs = QDateTime::currentMSecsSinceEpoch();
        if (m_pendingLiveRpm) {
            scheduleDriveEmit();
        }
    });

    connect(m_sendSpeedBtn, &QPushButton::clicked, this, &BenchWindow::sendSpeed);
    connect(m_sendRpmBtn, &QPushButton::clicked, this, &BenchWindow::sendRpm);

    connect(m_doorOpenBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"door\":\"open\"}"), QStringLiteral("Driver door input set to open."));
    });
    connect(m_doorClosedBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"door\":\"closed\"}"), QStringLiteral("Driver door input set to closed."));
    });
    connect(m_lockLockedBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"lock\":\"locked\"}"), QStringLiteral("Driver lock input set to locked."));
    });
    connect(m_lockUnlockedBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"lock\":\"unlocked\"}"), QStringLiteral("Driver lock input set to unlocked."));
    });

    connect(m_periodicCheck, &QCheckBox::toggled, this, [this](bool checked) {
        if (m_syncingControls) return;
        sendCommand(checked ? QStringLiteral("{\"paused\":false}") : QStringLiteral("{\"paused\":true}"),
                    checked ? QStringLiteral("Periodic speed resumed.") : QStringLiteral("Periodic speed paused."));
    });
    connect(m_sourceReadyCheck, &QCheckBox::toggled, this, [this](bool checked) {
        if (m_syncingControls) return;
        sendCommand(checked ? QStringLiteral("{\"source_ready\":true}") : QStringLiteral("{\"source_ready\":false}"),
                    checked ? QStringLiteral("Vehicle source restored.") : QStringLiteral("Vehicle source interrupted."));
    });
    connect(m_linkUpCheck, &QCheckBox::toggled, this, [this](bool checked) {
        if (m_syncingControls) return;
        sendCommand(checked ? QStringLiteral("{\"link_up\":true}") : QStringLiteral("{\"link_up\":false}"),
                    checked ? QStringLiteral("Waiting for host HELLO.") : QStringLiteral("Serial traffic silenced."));
    });
    connect(m_fragmentCheck, &QCheckBox::toggled, this, [this](bool checked) {
        if (m_syncingControls) return;
        sendCommand(checked ? QStringLiteral("{\"fragment\":true}") : QStringLiteral("{\"fragment\":false}"),
                    checked ? QStringLiteral("Fragmented writes enabled.") : QStringLiteral("Fragmented writes disabled."));
    });

    connect(m_heartbeatBtn, &QPushButton::clicked, this, &BenchWindow::sendHeartbeat);
    connect(m_attachBtn, &QPushButton::clicked, this, &BenchWindow::toggleAttach);
    connect(m_injectBtn, &QPushButton::clicked, this, &BenchWindow::injectFault);
    connect(m_freezeBtn, &QPushButton::clicked, this, &BenchWindow::toggleFreeze);
    connect(m_filterCombo, &QComboBox::currentIndexChanged, this, &BenchWindow::filterChanged);
    connect(m_packetTable, &QTableWidget::itemSelectionChanged, this, &BenchWindow::packetSelectionChanged);

    m_timer = new QTimer(this);
    connect(m_timer, &QTimer::timeout, this, &BenchWindow::pollSnapshot);
    m_timer->start(kUiPollIntervalMs);
    pollSnapshot();
}

void BenchWindow::applyTheme() {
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
            font-size: 26px;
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
        QLabel#scaleLabel {
            color: #768d9c;
            font-size: 11px;
            font-weight: 500;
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
        QSpinBox, QDoubleSpinBox, QComboBox {
            background-color: #0e1418;
            border: 1px solid #2e404b;
            border-radius: 5px;
            padding: 5px 8px;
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

void BenchWindow::setChipTone(QLabel *label, const QString &text, const QString &tone) {
    label->setText(text);
    const QString color = jsonColorForTone(tone);
    label->setStyleSheet(QStringLiteral("color: %1; border-color: %1;").arg(color));
}

void BenchWindow::setMeterState(QLabel *statusLabel, QLabel *valueLabel,
                                const QString &status, const QString &tone,
                                const QString &value, const QString &valueTone) {
    setChipTone(statusLabel, status, tone);
    valueLabel->setText(value);
    if (valueTone == QStringLiteral("warning")) {
        valueLabel->setStyleSheet(QStringLiteral("color: #f59e0b;"));
    } else {
        valueLabel->setStyleSheet(QStringLiteral("color: #f4f8fb;"));
    }
}

void BenchWindow::scheduleDriveEmit() {
    const qint64 now = QDateTime::currentMSecsSinceEpoch();
    if (now - m_lastDriveEmitMs >= kDriveEmitIntervalMs) {
        flushDriveControls();
    }
    if ((m_pendingLiveSpeed || m_pendingLiveRpm) && !m_driveTimer->isActive()) {
        m_driveTimer->start();
    }
}

void BenchWindow::flushDriveControls() {
    if (!m_pendingLiveSpeed && !m_pendingLiveRpm) {
        m_driveTimer->stop();
        return;
    }

    QStringList fields;
    QStringList summary;
    if (m_pendingLiveSpeed) {
        fields.append(QStringLiteral("\"speed\":%1").arg(m_liveSpeedValue, 0, 'f', 2));
        summary.append(QStringLiteral("%1 km/h").arg(m_liveSpeedValue, 0, 'f', 1));
        m_pendingLiveSpeed = false;
    }
    if (m_pendingLiveRpm) {
        fields.append(QStringLiteral("\"rpm\":%1").arg(m_liveRpmValue));
        summary.append(QStringLiteral("%1 rpm").arg(m_liveRpmValue));
        m_pendingLiveRpm = false;
    }

    m_lastDriveEmitMs = QDateTime::currentMSecsSinceEpoch();
    const QString jsonCmd = QStringLiteral("{%1}").arg(fields.join(QLatin1Char(',')));
    sendCommand(jsonCmd, QStringLiteral("Live: %1").arg(summary.join(QStringLiteral(" · "))), false);
}

void BenchWindow::sendCommand(const QString &jsonCmd, const QString &okMessage, bool refreshNow) {
    QByteArray utf8 = jsonCmd.toUtf8();
    char *errPtr = nullptr;
    const bool ok = bench_send_command_json(m_ctx, utf8.constData(), &errPtr);
    if (ok) {
        m_feedbackLabel->setText(okMessage);
        m_feedbackLabel->setStyleSheet(QStringLiteral("color: #22c55e; font-size: 12px;"));
        if (refreshNow) {
            pollSnapshot();
        }
    } else {
        QString err = errPtr ? QString::fromUtf8(errPtr) : QStringLiteral("Command failed");
        if (errPtr) bench_free_string(errPtr);
        m_feedbackLabel->setText(err);
        m_feedbackLabel->setStyleSheet(QStringLiteral("color: #ef4444; font-size: 12px;"));
    }
}

void BenchWindow::sendSpeed() {
    const double val = m_speedSpin->value();
    m_speedEdited = false;
    m_pendingLiveSpeed = false;
    sendCommand(QStringLiteral("{\"speed\":%1,\"sample\":true}").arg(val, 0, 'f', 2),
                QStringLiteral("Speed sample sent."));
}

void BenchWindow::sendRpm() {
    const int val = m_rpmSpin->value();
    m_rpmEdited = false;
    m_pendingLiveRpm = false;
    sendCommand(QStringLiteral("{\"rpm\":%1}").arg(val),
                QStringLiteral("Engine speed set."));
}

void BenchWindow::sendHeartbeat() {
    sendCommand(QStringLiteral("{\"heartbeat\":true}"), QStringLiteral("Heartbeat sent."));
}

void BenchWindow::toggleAttach() {
    const bool target = !m_attached;
    sendCommand(target ? QStringLiteral("{\"attached\":true}") : QStringLiteral("{\"attached\":false}"),
                target ? QStringLiteral("PTY attached. Waiting for HELLO.") : QStringLiteral("PTY detached."));
}

void BenchWindow::injectFault() {
    const QString fault = m_faultCombo->currentData().toString();
    sendCommand(QStringLiteral("{\"fault\":\"%1\"}").arg(fault),
                QStringLiteral("Fault injected (%1).").arg(m_faultCombo->currentText()));
}

void BenchWindow::toggleFreeze() {
    m_frozen = m_freezeBtn->isChecked();
    m_freezeBtn->setText(m_frozen ? QStringLiteral("Resume") : QStringLiteral("Freeze"));
    if (m_frozen) {
        m_frozenPackets = m_livePackets;
    } else {
        m_frozenPackets.clear();
    }
    renderPackets();
}

void BenchWindow::filterChanged() {
    renderPackets();
}

void BenchWindow::packetSelectionChanged() {
    const auto selected = m_packetTable->selectedItems();
    if (selected.isEmpty()) {
        m_selectedPacketId = -1;
        m_packetTitle->setText(QStringLiteral("Packet bytes"));
        m_packetSize->clear();
        m_packetHex->clear();
        return;
    }
    const qint64 id = selected.first()->data(Qt::UserRole).toLongLong();
    m_selectedPacketId = id;
    const auto &list = m_frozen ? m_frozenPackets : m_livePackets;
    for (const auto &pkt : list) {
        if (pkt.id == id) {
            QString title = pkt.kind;
            if (pkt.hasSequence) {
                title += QStringLiteral(" #%1").arg(pkt.sequence);
            }
            m_packetTitle->setText(title);
            m_packetSize->setText(QStringLiteral("%1 bytes%2")
                                      .arg(pkt.size)
                                      .arg(pkt.truncated ? QStringLiteral(" · prefix shown") : QString()));
            m_packetHex->setPlainText(pkt.hex);
            return;
        }
    }
}

void BenchWindow::pollSnapshot() {
    char *raw = bench_poll_snapshot_json(m_ctx);
    if (!raw) return;
    const QString json = QString::fromUtf8(raw);
    bench_free_string(raw);
    renderSnapshot(json);
}

void BenchWindow::renderSnapshot(const QString &jsonText) {
    const auto doc = QJsonDocument::fromJson(jsonText.toUtf8());
    if (!doc.isObject()) return;
    const QJsonObject root = doc.object();

    const QString receiver = root.value(QStringLiteral("receiver")).toString();
    const bool managed = root.value(QStringLiteral("managed")).toBool();
    const QString feedError = root.value(QStringLiteral("feed_error")).toString();

    QString receiverLabel = QStringLiteral("External receiver");
    QString receiverChipText = QStringLiteral("External / QEMU");
    if (receiver == QStringLiteral("both")) {
        receiverLabel = QStringLiteral("Shared with Starship cluster + infotainment windows (starship-vehicled + starshipd)");
        receiverChipText = QStringLiteral("Both + Bench");
    } else if (receiver == QStringLiteral("cluster")) {
        receiverLabel = QStringLiteral("Shared with Starship cluster window (starship-vehicled + starshipd)");
        receiverChipText = QStringLiteral("Cluster + Bench");
    } else if (receiver == QStringLiteral("standalone")) {
        receiverLabel = QStringLiteral("Standalone starship-vehicled");
        receiverChipText = QStringLiteral("Standalone vehicled");
    }
    m_receiverDesc->setText(receiverLabel);
    setChipTone(m_receiverChip, receiverChipText, QStringLiteral("quiet"));

    if (!feedError.isEmpty()) {
        m_noticeBanner->setText(QStringLiteral("Vehicle IPC: %1").arg(feedError));
        m_noticeBanner->setVisible(true);
    } else {
        m_noticeBanner->setVisible(false);
    }

    const QJsonObject input = root.value(QStringLiteral("input")).toObject();
    const bool wireActive = input.value(QStringLiteral("active")).toBool();
    const bool wireAttached = input.value(QStringLiteral("attached")).toBool();
    const bool simSourceReady = input.value(QStringLiteral("source_ready")).toBool();
    const bool simPaused = input.value(QStringLiteral("paused")).toBool();
    const QString device = root.value(QStringLiteral("device")).toString();

    const QJsonValue stateVal = root.value(QStringLiteral("state"));
    const QJsonObject state = stateVal.toObject();
    const bool hasState = stateVal.isObject();
    const bool connected = hasState && state.value(QStringLiteral("adapter_connected")).toBool();
    const bool sourceReadyState = hasState && state.value(QStringLiteral("source_ready")).toBool();

    if (connected) {
        setChipTone(m_sessionChip, QStringLiteral("Adapter connected"), QStringLiteral("good"));
    } else if (hasState) {
        setChipTone(m_sessionChip, QStringLiteral("Adapter disconnected"), QStringLiteral("quiet"));
    } else if (wireActive) {
        setChipTone(m_sessionChip, QStringLiteral("QEMU link active"), QStringLiteral("good"));
        m_receiverDesc->setText(QStringLiteral("Streaming over QEMU USB-Serial chardev (live Cluster UI runs in VM)"));
    } else if (wireAttached) {
        setChipTone(m_sessionChip, QStringLiteral("Socket open · awaiting HELLO"), QStringLiteral("warning"));
        m_receiverDesc->setText(QStringLiteral("Connected to QEMU socket; waiting for guest starship-vehicled HELLO"));
    } else {
        setChipTone(m_sessionChip, QStringLiteral("Waiting for vehicled"), QStringLiteral("quiet"));
    }

    if (hasState) {
        if (sourceReadyState) {
            setChipTone(m_sourceChip, QStringLiteral("Source ready"), QStringLiteral("good"));
        } else {
            setChipTone(m_sourceChip, QStringLiteral("Source unavailable"),
                        connected ? QStringLiteral("warning") : QStringLiteral("quiet"));
        }
    } else if (wireActive) {
        setChipTone(m_sourceChip,
                    simSourceReady ? QStringLiteral("Source ready") : QStringLiteral("Source unavailable"),
                    simSourceReady ? QStringLiteral("good") : QStringLiteral("warning"));
    } else {
        setChipTone(m_sourceChip, QStringLiteral("Source unavailable"), QStringLiteral("quiet"));
    }

    const QJsonValue adapterVal = state.value(QStringLiteral("adapter"));
    if (adapterVal.isObject()) {
        const QJsonObject manifestObj = adapterVal.toObject();
        const QJsonObject ad = manifestObj.value(QStringLiteral("adapter")).toObject();
        const QString wm = manifestObj.value(QStringLiteral("write_mode")).toString() == QStringLiteral("listen_only")
            ? QStringLiteral("Listen-only")
            : QStringLiteral("Write enabled");
        m_adapterLabel->setText(QStringLiteral("%1 · %2 · FW %3 · %4")
                                    .arg(ad.value(QStringLiteral("name")).toString(),
                                         ad.value(QStringLiteral("profile")).toString(),
                                         ad.value(QStringLiteral("firmware_version")).toString(),
                                         wm));
    } else if (!hasState && wireActive) {
        m_adapterLabel->setText(QStringLiteral("ProtoStar Bench Simulator · cluster · QEMU (%1)").arg(device));
    } else {
        m_adapterLabel->setText(connected ? QStringLiteral("Adapter details unavailable")
                                          : QStringLiteral("Waiting for manifest"));
    }

    const QJsonObject signalsObj = state.value(QStringLiteral("signals")).toObject();
    auto readMeter = [&](const QString &key, QLabel *statusLbl, QLabel *valueLbl, auto fmtFn, auto wireFallbackFn) {
        QString status = QStringLiteral("Unavailable");
        QString tone = QStringLiteral("quiet");
        QString text = QStringLiteral("—");
        QString valTone = QStringLiteral("quiet");

        if (connected) {
            if (!signalsObj.contains(key)) {
                status = QStringLiteral("Unsupported");
            } else {
                const QJsonValue entryVal = signalsObj.value(key);
                if (entryVal.isNull() || !entryVal.isObject()) {
                    status = QStringLiteral("Unknown");
                } else {
                    const QJsonObject entry = entryVal.toObject();
                    const QString readingStatus = entry.value(QStringLiteral("status")).toString();
                    if (readingStatus == QStringLiteral("stale")) {
                        status = QStringLiteral("Stale");
                        tone = QStringLiteral("warning");
                    } else if (readingStatus == QStringLiteral("current")) {
                        status = QStringLiteral("Current");
                        tone = QStringLiteral("good");
                        const auto formatted = fmtFn(entry.value(QStringLiteral("value")));
                        text = formatted.first;
                        valTone = formatted.second;
                    }
                }
            }
        } else if (!hasState && wireActive && simSourceReady) {
            const auto fallback = wireFallbackFn();
            status = fallback.status;
            tone = fallback.tone;
            text = fallback.text;
            valTone = fallback.valTone;
        }
        setMeterState(statusLbl, valueLbl, status, tone, text, valTone);
    };

    struct WireFallback {
        QString status;
        QString tone;
        QString text;
        QString valTone;
    };

    readMeter(QStringLiteral("vehicle.speed"), m_speedStatus, m_speedValue,
              [](const QJsonValue &v) -> QPair<QString, QString> {
                  return {QStringLiteral("%1 km/h").arg(v.toDouble(), 0, 'f', 2), QStringLiteral("quiet")};
              },
              [&]() -> WireFallback {
                  if (simPaused) {
                      return {QStringLiteral("Paused TX"), QStringLiteral("warning"), QStringLiteral("—"), QStringLiteral("quiet")};
                  }
                  return {QStringLiteral("Sent (wire)"), QStringLiteral("good"),
                          QStringLiteral("%1 km/h").arg(input.value(QStringLiteral("speed")).toDouble(), 0, 'f', 2),
                          QStringLiteral("quiet")};
              });
    readMeter(QStringLiteral("doors.driver.ajar"), m_doorStatus, m_doorValue,
              [](const QJsonValue &v) -> QPair<QString, QString> {
                  const bool open = v.toBool();
                  return {open ? QStringLiteral("Open") : QStringLiteral("Closed"),
                          open ? QStringLiteral("warning") : QStringLiteral("quiet")};
              },
              [&]() -> WireFallback {
                  const bool open = input.value(QStringLiteral("door")).toString() == QStringLiteral("open");
                  return {QStringLiteral("Sent (wire)"), QStringLiteral("good"),
                          open ? QStringLiteral("Open") : QStringLiteral("Closed"),
                          open ? QStringLiteral("warning") : QStringLiteral("quiet")};
              });
    readMeter(QStringLiteral("engine.rpm"), m_rpmStatus, m_rpmValue,
              [](const QJsonValue &v) -> QPair<QString, QString> {
                  const qint64 rpm = v.toInteger();
                  return {QStringLiteral("%1 rpm").arg(QLocale().toString(rpm)), QStringLiteral("quiet")};
              },
              [&]() -> WireFallback {
                  const qint64 rpm = input.value(QStringLiteral("rpm")).toInteger();
                  return {QStringLiteral("Sent (wire)"), QStringLiteral("good"),
                          QStringLiteral("%1 rpm").arg(QLocale().toString(rpm)),
                          QStringLiteral("quiet")};
              });
    readMeter(QStringLiteral("doors.driver.locked"), m_lockStatus, m_lockValue,
              [](const QJsonValue &v) -> QPair<QString, QString> {
                  const bool locked = v.toBool();
                  return {locked ? QStringLiteral("Locked") : QStringLiteral("Unlocked"), QStringLiteral("quiet")};
              },
              [&]() -> WireFallback {
                  const bool locked = input.value(QStringLiteral("lock")).toString() == QStringLiteral("locked");
                  return {QStringLiteral("Sent (wire)"), QStringLiteral("good"),
                          locked ? QStringLiteral("Locked") : QStringLiteral("Unlocked"),
                          QStringLiteral("quiet")};
              });

    // Sync controls
    const qint64 nowMs = QDateTime::currentMSecsSinceEpoch();
    m_syncingControls = true;
    if (!m_speedEdited && !m_pendingLiveSpeed && !m_speedSlider->isSliderDown()
        && (nowMs - m_lastSpeedSliderMs > kSliderSyncGraceMs)) {
        const double snapSpeed = input.value(QStringLiteral("speed")).toDouble();
        m_speedSpin->setValue(snapSpeed);
        m_speedSlider->setValue(qBound(0, static_cast<int>(qRound(snapSpeed * 10.0)), kSpeedSliderMaxTenths));
    }
    if (!m_rpmEdited && !m_pendingLiveRpm && !m_rpmSlider->isSliderDown()
        && (nowMs - m_lastRpmSliderMs > kSliderSyncGraceMs)) {
        const int snapRpm = input.value(QStringLiteral("rpm")).toInt();
        m_rpmSpin->setValue(snapRpm);
        m_rpmSlider->setValue(qBound(0, snapRpm, kRpmSliderMax));
    }
    const QString door = input.value(QStringLiteral("door")).toString();
    m_doorOpenBtn->setChecked(door == QStringLiteral("open"));
    m_doorClosedBtn->setChecked(door == QStringLiteral("closed"));

    const QString lock = input.value(QStringLiteral("lock")).toString();
    m_lockLockedBtn->setChecked(lock == QStringLiteral("locked"));
    m_lockUnlockedBtn->setChecked(lock == QStringLiteral("unlocked"));

    const bool active = wireActive;
    m_attached = wireAttached;

    m_periodicCheck->setChecked(!simPaused);
    m_sourceReadyCheck->setChecked(simSourceReady);
    m_linkUpCheck->setChecked(input.value(QStringLiteral("link_up")).toBool());
    m_fragmentCheck->setChecked(input.value(QStringLiteral("fragment")).toBool());
    m_syncingControls = false;

    m_sendSpeedBtn->setEnabled(active && simSourceReady);
    m_sendRpmBtn->setEnabled(active && simSourceReady);
    m_heartbeatBtn->setEnabled(active);
    m_injectBtn->setEnabled(active);
    m_attachBtn->setVisible(managed);
    m_attachBtn->setText(m_attached ? QStringLiteral("Detach PTY") : QStringLiteral("Attach PTY"));
    m_footerEndpoint->setText(m_attached ? device : QStringLiteral("%1 · detached").arg(device));

    const QString manifestPretty = root.value(QStringLiteral("manifest")).toString();
    if (m_manifestView->toPlainText() != manifestPretty) {
        m_manifestView->setPlainText(manifestPretty);
    }

    const QJsonArray logsArr = root.value(QStringLiteral("logs")).toArray();
    QStringList lines;
    for (const auto &item : logsArr) {
        lines.append(item.toString());
    }
    const QString logsText = lines.join(QLatin1Char('\n'));
    if (m_logsView->toPlainText() != logsText) {
        m_logsView->setPlainText(logsText);
    }

    const qint64 rev = root.value(QStringLiteral("packet_revision")).toInteger(-1);
    if (rev != m_lastPacketRevision) {
        m_lastPacketRevision = rev;
        m_livePackets.clear();
        const QJsonArray pkts = root.value(QStringLiteral("packets")).toArray();
        for (const auto &v : pkts) {
            const QJsonObject o = v.toObject();
            PacketItem item;
            item.id = o.value(QStringLiteral("id")).toInteger();
            item.time = o.value(QStringLiteral("time")).toDouble();
            item.direction = o.value(QStringLiteral("direction")).toString();
            item.kind = o.value(QStringLiteral("kind")).toString();
            const QJsonValue seqVal = o.value(QStringLiteral("sequence"));
            item.hasSequence = !seqVal.isNull();
            item.sequence = seqVal.toInt();
            item.crc = o.value(QStringLiteral("crc")).toString();
            item.detail = o.value(QStringLiteral("detail")).toString();
            item.issue = o.value(QStringLiteral("issue")).toString();
            item.hex = o.value(QStringLiteral("hex")).toString();
            item.size = o.value(QStringLiteral("size")).toInt();
            item.truncated = o.value(QStringLiteral("truncated")).toBool();
            m_livePackets.append(item);
        }
        if (!m_frozen) {
            renderPackets();
        }
    }
}

void BenchWindow::renderPackets() {
    const auto &source = m_frozen ? m_frozenPackets : m_livePackets;
    const QString filter = m_filterCombo->currentData().toString();

    QList<PacketItem> visible;
    for (const auto &pkt : source) {
        bool match = false;
        if (filter == QStringLiteral("all")) {
            match = true;
        } else if (filter == QStringLiteral("session")) {
            match = (pkt.kind != QStringLiteral("OBSERVATION") && pkt.kind != QStringLiteral("HEARTBEAT")) ||
                    pkt.crc != QStringLiteral("ok") || !pkt.issue.isEmpty() ||
                    pkt.detail.startsWith(QStringLiteral("Invalid"));
        } else {
            match = pkt.kind == filter;
        }
        if (match) {
            visible.append(pkt);
        }
    }

    // Show newest 120 packets, newest at top
    const qsizetype startIdx = visible.size() > 120 ? visible.size() - 120 : 0;
    QList<PacketItem> shown;
    shown.reserve(visible.size() - startIdx);
    for (qsizetype i = visible.size() - 1; i >= startIdx; --i) {
        shown.append(visible.at(i));
    }

    m_packetTable->setUpdatesEnabled(false);
    m_packetTable->blockSignals(true);
    m_packetTable->setRowCount(shown.size());
    int selectedRow = -1;
    for (int row = 0; row < shown.size(); ++row) {
        const auto &pkt = shown.at(row);
        if (pkt.id == m_selectedPacketId) {
            selectedRow = row;
        }
        auto setCell = [&](int col, const QString &text, const QColor *fg = nullptr, const QVariant *userRole = nullptr) {
            auto *item = m_packetTable->item(row, col);
            if (!item) {
                item = new QTableWidgetItem();
                m_packetTable->setItem(row, col, item);
            }
            item->setText(text);
            if (fg) {
                item->setForeground(*fg);
            }
            if (userRole) {
                item->setData(Qt::UserRole, *userRole);
            }
        };

        const QVariant idVar(pkt.id);
        setCell(0, QStringLiteral("+%1s").arg(pkt.time, 0, 'f', 3), nullptr, &idVar);
        setCell(1, pkt.direction == QStringLiteral("host")
                       ? QStringLiteral("Host -> adapter")
                       : QStringLiteral("Adapter -> host"));
        setCell(2, pkt.kind);
        setCell(3, pkt.hasSequence ? QString::number(pkt.sequence) : QStringLiteral("—"));

        const QString crcLabel = pkt.crc == QStringLiteral("ok") ? QStringLiteral("OK")
                                 : pkt.crc == QStringLiteral("bad") ? QStringLiteral("BAD")
                                 : QStringLiteral("—");
        const QColor crcColor(pkt.crc == QStringLiteral("ok") ? QStringLiteral("#22c55e")
                                                              : QStringLiteral("#ef4444"));
        setCell(4, crcLabel, &crcColor);

        QString summary = pkt.detail;
        if (!pkt.issue.isEmpty()) {
            summary = summary.isEmpty() ? pkt.issue : QStringLiteral("%1 · %2").arg(summary, pkt.issue);
        }
        setCell(5, summary);
    }

    if (selectedRow >= 0) {
        m_packetTable->selectRow(selectedRow);
    } else if (!shown.isEmpty() && m_selectedPacketId < 0) {
        int defaultRow = 0;
        for (int row = 0; row < shown.size(); ++row) {
            if (shown.at(row).kind == QStringLiteral("HELLO")) {
                defaultRow = row;
                break;
            }
        }
        m_packetTable->selectRow(defaultRow);
    } else {
        m_selectedPacketId = -1;
        m_packetTitle->setText(QStringLiteral("Packet bytes"));
        m_packetSize->clear();
        m_packetHex->clear();
    }
    m_packetTable->blockSignals(false);
    m_packetTable->setUpdatesEnabled(true);
    if (m_packetTable->currentRow() >= 0) {
        packetSelectionChanged();
    }
}

extern "C" int bench_run_qt(int argc, char **argv, void *ctx) {
    QApplication app(argc, argv);
    app.setApplicationName(QStringLiteral("ProtoStar Bench"));
    BenchWindow window(ctx);
    window.show();
    return app.exec();
}
