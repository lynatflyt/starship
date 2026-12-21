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

// AOSP VHAL enum constants matching protostar-types::vhal
constexpr int kGearNeutral = 0x0001;
constexpr int kGearReverse = 0x0002;
constexpr int kGearPark = 0x0004;
constexpr int kGearDrive = 0x0008;
constexpr int kGear1 = 0x0010;
constexpr int kGear2 = 0x0020;
constexpr int kGear3 = 0x0040;

constexpr int kTurnNone = 0;
constexpr int kTurnRight = 1;
constexpr int kTurnLeft = 2;
constexpr int kTurnBoth = 3;

constexpr int kLightOff = 0;
constexpr int kLightOn = 1;
constexpr int kLightDrl = 2;

QString gearLabel(int code) {
    switch (code) {
    case kGearPark: return QStringLiteral("P");
    case kGearReverse: return QStringLiteral("R");
    case kGearNeutral: return QStringLiteral("N");
    case kGearDrive: return QStringLiteral("D");
    case kGear1: return QStringLiteral("1");
    case kGear2: return QStringLiteral("2");
    case kGear3: return QStringLiteral("3");
    default: return QStringLiteral("?");
    }
}

QString turnLabel(int code) {
    switch (code) {
    case kTurnLeft: return QStringLiteral("Left");
    case kTurnRight: return QStringLiteral("Right");
    case kTurnBoth: return QStringLiteral("Both");
    default: return QStringLiteral("Off");
    }
}

QString lightLabel(int code) {
    switch (code) {
    case kLightOn: return QStringLiteral("On");
    case kLightDrl: return QStringLiteral("DRL");
    default: return QStringLiteral("Off");
    }
}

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
    layout->setContentsMargins(12, 10, 12, 10);
    layout->setSpacing(4);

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

QWidget *wrapInScroll(QWidget *inner) {
    auto *scroll = new QScrollArea();
    scroll->setWidgetResizable(true);
    scroll->setFrameShape(QFrame::NoFrame);
    scroll->setWidget(inner);
    return scroll;
}

QLabel *makeSectionHeading(const QString &text) {
    auto *lbl = new QLabel(text);
    lbl->setObjectName(QStringLiteral("sectionHeading"));
    return lbl;
}

} // namespace

BenchWindow::BenchWindow(void *ctx, QWidget *parent)
    : QMainWindow(parent), m_ctx(ctx) {
    setWindowTitle(QStringLiteral("ProtoStar Bench — Starship VHAL Adapter Visualizer"));
    resize(1420, 900);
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
    auto *subtitle = new QLabel(QStringLiteral("ProtoStar 1.0 · VHAL Property+Area Catalog · Rust + Qt 6"));
    subtitle->setObjectName(QStringLiteral("subtle"));
    titleBox->addWidget(title);
    titleBox->addWidget(subtitle);

    auto *protoChip = new QLabel(QStringLiteral("PROTOSTAR 1.0 · VHAL"));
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

    // Cluster readings summary strip
    auto *clusterGroup = new QGroupBox(QStringLiteral("Cluster Readings"));
    auto *clusterLayout = new QVBoxLayout(clusterGroup);
    clusterLayout->setSpacing(8);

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
    metersRow->setSpacing(8);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Speed"), QStringLiteral("vehicle.speed"), &m_speedStatus, &m_speedValue), 1);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Engine"), QStringLiteral("engine.rpm"), &m_rpmStatus, &m_rpmValue), 1);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Gear"), QStringLiteral("transmission.gear"), &m_gearStatus, &m_gearValue), 1);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Doors & Locks"), QStringLiteral("doors.ajar / locked"), &m_doorsStatus, &m_doorsValue), 1);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Lights & Warnings"), QStringLiteral("lights.*"), &m_warningsStatus, &m_warningsValue), 1);
    metersRow->addWidget(makeMeterCard(QStringLiteral("Energy & Tires"), QStringLiteral("fuel / ev / tires"), &m_energyStatus, &m_energyValue), 1);
    clusterLayout->addLayout(metersRow);
    root->addWidget(clusterGroup);

    // Main horizontal splitter: Tabbed Adapter Controls | Wire Monitor & Diagnostics
    auto *mainSplit = new QSplitter(Qt::Horizontal, central);
    mainSplit->setChildrenCollapsible(false);

    // Left: Category-tabbed controls + shared feedback strip
    auto *leftContainer = new QWidget(mainSplit);
    leftContainer->setMinimumWidth(410);
    leftContainer->setMaximumWidth(520);
    auto *leftLayout = new QVBoxLayout(leftContainer);
    leftLayout->setContentsMargins(0, 0, 0, 0);
    leftLayout->setSpacing(6);

    auto *controlTabs = new QTabWidget(leftContainer);
    controlTabs->addTab(buildDriveTab(), QStringLiteral("Drive"));
    controlTabs->addTab(buildDoorsTab(), QStringLiteral("Doors"));
    controlTabs->addTab(buildWarningsTab(), QStringLiteral("Warnings"));
    controlTabs->addTab(buildClimateTiresTab(), QStringLiteral("Climate & Tires"));
    controlTabs->addTab(buildLinkFaultsTab(), QStringLiteral("Link & Faults"));
    leftLayout->addWidget(controlTabs, 1);

    m_feedbackLabel = new QLabel(QStringLiteral("Ready. Adjust any category tab to stream live ProtoStar frames."));
    m_feedbackLabel->setObjectName(QStringLiteral("subtle"));
    m_feedbackLabel->setWordWrap(true);
    m_feedbackLabel->setContentsMargins(4, 2, 4, 2);
    leftLayout->addWidget(m_feedbackLabel);

    // Right: Vertical splitter for Wire Monitor and Manifest/Logs Tabs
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
    tabs->addTab(m_manifestView, QStringLiteral("Adapter Manifest (sim.vhal)"));
    tabs->addTab(m_logsView, QStringLiteral("Receiver Log"));

    rightSplit->addWidget(wireGroup);
    rightSplit->addWidget(tabs);
    rightSplit->setStretchFactor(0, 3);
    rightSplit->setStretchFactor(1, 2);

    mainSplit->addWidget(leftContainer);
    mainSplit->addWidget(rightSplit);
    mainSplit->setStretchFactor(0, 0);
    mainSplit->setStretchFactor(1, 1);
    root->addWidget(mainSplit, 1);

    setCentralWidget(central);

    m_footerEndpoint = new QLabel(QStringLiteral("Initializing endpoint…"));
    m_footerEndpoint->setObjectName(QStringLiteral("subtle"));
    statusBar()->addWidget(m_footerEndpoint, 1);

    // Timers & shared wire signals
    m_driveTimer = new QTimer(this);
    m_driveTimer->setInterval(kDriveEmitIntervalMs);
    connect(m_driveTimer, &QTimer::timeout, this, &BenchWindow::flushDriveControls);

    connect(m_freezeBtn, &QPushButton::clicked, this, &BenchWindow::toggleFreeze);
    connect(m_filterCombo, &QComboBox::currentIndexChanged, this, &BenchWindow::filterChanged);
    connect(m_packetTable, &QTableWidget::itemSelectionChanged, this, &BenchWindow::packetSelectionChanged);

    m_timer = new QTimer(this);
    connect(m_timer, &QTimer::timeout, this, &BenchWindow::pollSnapshot);
    m_timer->start(kUiPollIntervalMs);
    pollSnapshot();
}

QWidget *BenchWindow::buildDriveTab() {
    auto *panel = new QWidget();
    auto *layout = new QVBoxLayout(panel);
    layout->setContentsMargins(12, 12, 12, 12);
    layout->setSpacing(9);

    // Speed
    layout->addWidget(makeSectionHeading(QStringLiteral("Speed · Gas / Brakes (km/h)")));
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
    layout->addLayout(speedRow);
    layout->addWidget(m_speedSlider);
    layout->addLayout(makeScaleLegend(QStringLiteral("0"), QStringLiteral("120"), QStringLiteral("240 km/h")));

    // RPM
    layout->addWidget(makeSectionHeading(QStringLiteral("Engine Speed · Revs (rpm)")));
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
    layout->addLayout(rpmRow);
    layout->addWidget(m_rpmSlider);
    layout->addLayout(makeScaleLegend(QStringLiteral("0"), QStringLiteral("4000"), QStringLiteral("8000 rpm")));

    // Gear selector
    layout->addWidget(makeSectionHeading(QStringLiteral("Transmission Gear (GEAR_SELECTION)")));
    auto *gearRow = new QHBoxLayout();
    gearRow->setSpacing(6);
    const QList<QPair<int, QString>> gears = {
        {kGearPark, QStringLiteral("P")},
        {kGearReverse, QStringLiteral("R")},
        {kGearNeutral, QStringLiteral("N")},
        {kGearDrive, QStringLiteral("D")},
        {kGear1, QStringLiteral("1")},
        {kGear2, QStringLiteral("2")},
        {kGear3, QStringLiteral("3")},
    };
    for (const auto &g : gears) {
        auto *btn = new QPushButton(g.second);
        btn->setCheckable(true);
        gearRow->addWidget(btn);
        m_gearButtons.insert(g.first, btn);
        const int gearCode = g.first;
        const QString lbl = g.second;
        connect(btn, &QPushButton::clicked, this, [this, gearCode, lbl]() {
            sendCommand(QStringLiteral("{\"gear\":%1}").arg(gearCode),
                        QStringLiteral("Gear set to %1.").arg(lbl));
        });
    }
    layout->addLayout(gearRow);

    // Fuel & EV battery
    layout->addWidget(makeSectionHeading(QStringLiteral("Energy Levels (FUEL_LEVEL / EV_BATTERY_LEVEL)")));
    auto *fuelRow = new QHBoxLayout();
    fuelRow->addWidget(new QLabel(QStringLiteral("Fuel (%)")));
    m_fuelSpin = new QDoubleSpinBox();
    m_fuelSpin->setRange(0.0, 100.0);
    m_fuelSpin->setDecimals(1);
    m_fuelSpin->setSingleStep(5.0);
    m_fuelSpin->setSuffix(QStringLiteral(" %"));
    fuelRow->addStretch();
    fuelRow->addWidget(m_fuelSpin);
    m_fuelSlider = new QSlider(Qt::Horizontal);
    m_fuelSlider->setRange(0, 1000);
    layout->addLayout(fuelRow);
    layout->addWidget(m_fuelSlider);

    auto *evRow = new QHBoxLayout();
    evRow->addWidget(new QLabel(QStringLiteral("EV Battery (%)")));
    m_evSpin = new QDoubleSpinBox();
    m_evSpin->setRange(0.0, 100.0);
    m_evSpin->setDecimals(1);
    m_evSpin->setSingleStep(5.0);
    m_evSpin->setSuffix(QStringLiteral(" %"));
    evRow->addStretch();
    evRow->addWidget(m_evSpin);
    m_evSlider = new QSlider(Qt::Horizontal);
    m_evSlider->setRange(0, 1000);
    layout->addLayout(evRow);
    layout->addWidget(m_evSlider);

    auto *driveNote = new QLabel(QStringLiteral("Speed & RPM sliders stream live at ~40 Hz over 115200 8N1 serial."));
    driveNote->setObjectName(QStringLiteral("scaleLabel"));
    layout->addWidget(driveNote);
    layout->addStretch();

    // Connect drive tab signals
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
        if (m_pendingLiveSpeed) scheduleDriveEmit();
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
        if (m_pendingLiveRpm) scheduleDriveEmit();
    });
    connect(m_sendSpeedBtn, &QPushButton::clicked, this, &BenchWindow::sendSpeed);
    connect(m_sendRpmBtn, &QPushButton::clicked, this, &BenchWindow::sendRpm);

    auto wireTenthsSlider = [this](QDoubleSpinBox *spin, QSlider *slider, const QString &jsonKey, const QString &label, const QString &unit) {
        connect(slider, &QSlider::valueChanged, this, [this, spin, jsonKey, label, unit](int raw) {
            if (m_syncingControls) return;
            const double val = static_cast<double>(raw) / 10.0;
            m_syncingControls = true;
            spin->setValue(val);
            m_syncingControls = false;
            m_lastAuxControlMs = QDateTime::currentMSecsSinceEpoch();
            sendCommand(QStringLiteral("{\"%1\":%2}").arg(jsonKey).arg(val, 0, 'f', 1),
                        QStringLiteral("%1 set to %2 %3.").arg(label).arg(val, 0, 'f', 1).arg(unit),
                        false);
        });
        connect(spin, &QDoubleSpinBox::valueChanged, this, [this, slider, jsonKey, label, unit](double val) {
            if (m_syncingControls) return;
            m_syncingControls = true;
            slider->setValue(qRound(val * 10.0));
            m_syncingControls = false;
            m_lastAuxControlMs = QDateTime::currentMSecsSinceEpoch();
            sendCommand(QStringLiteral("{\"%1\":%2}").arg(jsonKey).arg(val, 0, 'f', 1),
                        QStringLiteral("%1 set to %2 %3.").arg(label).arg(val, 0, 'f', 1).arg(unit),
                        false);
        });
    };
    wireTenthsSlider(m_fuelSpin, m_fuelSlider, QStringLiteral("fuel_level"), QStringLiteral("Fuel level"), QStringLiteral("%"));
    wireTenthsSlider(m_evSpin, m_evSlider, QStringLiteral("ev_battery_level"), QStringLiteral("EV battery"), QStringLiteral("%"));

    return wrapInScroll(panel);
}

QWidget *BenchWindow::buildDoorsTab() {
    auto *panel = new QWidget();
    auto *layout = new QVBoxLayout(panel);
    layout->setContentsMargins(12, 12, 12, 12);
    layout->setSpacing(8);

    auto addDoorRow = [&](QGridLayout *grid, int row, const QString &label,
                          const QString &onText, const QString &offText,
                          TogglePair &pair, auto onClick, auto offClick) {
        auto *lbl = new QLabel(label);
        pair.onBtn = new QPushButton(onText);
        pair.offBtn = new QPushButton(offText);
        pair.onBtn->setCheckable(true);
        pair.offBtn->setCheckable(true);
        grid->addWidget(lbl, row, 0);
        grid->addWidget(pair.onBtn, row, 1);
        grid->addWidget(pair.offBtn, row, 2);
        connect(pair.onBtn, &QPushButton::clicked, this, onClick);
        connect(pair.offBtn, &QPushButton::clicked, this, offClick);
    };

    layout->addWidget(makeSectionHeading(QStringLiteral("Doors & Closures (DOOR_POS)")));
    auto *doorGrid = new QGridLayout();
    doorGrid->setSpacing(6);
    addDoorRow(doorGrid, 0, QStringLiteral("Driver (Row 1 L)"), QStringLiteral("Open"), QStringLiteral("Closed"), m_doorDriver,
               [this]() { sendCommand(QStringLiteral("{\"door\":\"open\"}"), QStringLiteral("Driver door open.")); },
               [this]() { sendCommand(QStringLiteral("{\"door\":\"closed\"}"), QStringLiteral("Driver door closed.")); });
    addDoorRow(doorGrid, 1, QStringLiteral("Passenger (Row 1 R)"), QStringLiteral("Open"), QStringLiteral("Closed"), m_doorPassenger,
               [this]() { sendCommand(QStringLiteral("{\"door_passenger\":true}"), QStringLiteral("Passenger door open.")); },
               [this]() { sendCommand(QStringLiteral("{\"door_passenger\":false}"), QStringLiteral("Passenger door closed.")); });
    addDoorRow(doorGrid, 2, QStringLiteral("Rear Left (Row 2 L)"), QStringLiteral("Open"), QStringLiteral("Closed"), m_doorRearLeft,
               [this]() { sendCommand(QStringLiteral("{\"door_rear_left\":true}"), QStringLiteral("Rear left door open.")); },
               [this]() { sendCommand(QStringLiteral("{\"door_rear_left\":false}"), QStringLiteral("Rear left door closed.")); });
    addDoorRow(doorGrid, 3, QStringLiteral("Rear Right (Row 2 R)"), QStringLiteral("Open"), QStringLiteral("Closed"), m_doorRearRight,
               [this]() { sendCommand(QStringLiteral("{\"door_rear_right\":true}"), QStringLiteral("Rear right door open.")); },
               [this]() { sendCommand(QStringLiteral("{\"door_rear_right\":false}"), QStringLiteral("Rear right door closed.")); });
    addDoorRow(doorGrid, 4, QStringLiteral("Hood"), QStringLiteral("Open"), QStringLiteral("Closed"), m_doorHood,
               [this]() { sendCommand(QStringLiteral("{\"door_hood\":true}"), QStringLiteral("Hood open.")); },
               [this]() { sendCommand(QStringLiteral("{\"door_hood\":false}"), QStringLiteral("Hood closed.")); });
    addDoorRow(doorGrid, 5, QStringLiteral("Trunk / Rear"), QStringLiteral("Open"), QStringLiteral("Closed"), m_doorRear,
               [this]() { sendCommand(QStringLiteral("{\"door_rear\":true}"), QStringLiteral("Trunk open.")); },
               [this]() { sendCommand(QStringLiteral("{\"door_rear\":false}"), QStringLiteral("Trunk closed.")); });
    layout->addLayout(doorGrid);

    auto *doorBulkRow = new QHBoxLayout();
    auto *openAllBtn = new QPushButton(QStringLiteral("Open all doors"));
    auto *closeAllBtn = new QPushButton(QStringLiteral("Close all doors"));
    doorBulkRow->addWidget(openAllBtn);
    doorBulkRow->addWidget(closeAllBtn);
    layout->addLayout(doorBulkRow);
    connect(openAllBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"door\":\"open\",\"door_passenger\":true,\"door_rear_left\":true,\"door_rear_right\":true,\"door_hood\":true,\"door_rear\":true}"),
                    QStringLiteral("All doors & closures opened."));
    });
    connect(closeAllBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"door\":\"closed\",\"door_passenger\":false,\"door_rear_left\":false,\"door_rear_right\":false,\"door_hood\":false,\"door_rear\":false}"),
                    QStringLiteral("All doors & closures closed."));
    });

    layout->addWidget(makeSectionHeading(QStringLiteral("Door Locks (DOOR_LOCK)")));
    auto *lockGrid = new QGridLayout();
    lockGrid->setSpacing(6);
    addDoorRow(lockGrid, 0, QStringLiteral("Driver (Row 1 L)"), QStringLiteral("Locked"), QStringLiteral("Unlocked"), m_lockDriver,
               [this]() { sendCommand(QStringLiteral("{\"lock\":\"locked\"}"), QStringLiteral("Driver door locked.")); },
               [this]() { sendCommand(QStringLiteral("{\"lock\":\"unlocked\"}"), QStringLiteral("Driver door unlocked.")); });
    addDoorRow(lockGrid, 1, QStringLiteral("Passenger (Row 1 R)"), QStringLiteral("Locked"), QStringLiteral("Unlocked"), m_lockPassenger,
               [this]() { sendCommand(QStringLiteral("{\"lock_passenger\":true}"), QStringLiteral("Passenger door locked.")); },
               [this]() { sendCommand(QStringLiteral("{\"lock_passenger\":false}"), QStringLiteral("Passenger door unlocked.")); });
    addDoorRow(lockGrid, 2, QStringLiteral("Rear Left (Row 2 L)"), QStringLiteral("Locked"), QStringLiteral("Unlocked"), m_lockRearLeft,
               [this]() { sendCommand(QStringLiteral("{\"lock_rear_left\":true}"), QStringLiteral("Rear left door locked.")); },
               [this]() { sendCommand(QStringLiteral("{\"lock_rear_left\":false}"), QStringLiteral("Rear left door unlocked.")); });
    addDoorRow(lockGrid, 3, QStringLiteral("Rear Right (Row 2 R)"), QStringLiteral("Locked"), QStringLiteral("Unlocked"), m_lockRearRight,
               [this]() { sendCommand(QStringLiteral("{\"lock_rear_right\":true}"), QStringLiteral("Rear right door locked.")); },
               [this]() { sendCommand(QStringLiteral("{\"lock_rear_right\":false}"), QStringLiteral("Rear right door unlocked.")); });
    layout->addLayout(lockGrid);

    auto *lockBulkRow = new QHBoxLayout();
    auto *lockAllBtn = new QPushButton(QStringLiteral("Lock all"));
    auto *unlockAllBtn = new QPushButton(QStringLiteral("Unlock all"));
    lockBulkRow->addWidget(lockAllBtn);
    lockBulkRow->addWidget(unlockAllBtn);
    layout->addLayout(lockBulkRow);
    connect(lockAllBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"lock\":\"locked\",\"lock_passenger\":true,\"lock_rear_left\":true,\"lock_rear_right\":true}"),
                    QStringLiteral("All cabin doors locked."));
    });
    connect(unlockAllBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"lock\":\"unlocked\",\"lock_passenger\":false,\"lock_rear_left\":false,\"lock_rear_right\":false}"),
                    QStringLiteral("All cabin doors unlocked."));
    });

    layout->addStretch();
    return wrapInScroll(panel);
}

QWidget *BenchWindow::buildWarningsTab() {
    auto *panel = new QWidget();
    auto *layout = new QVBoxLayout(panel);
    layout->setContentsMargins(12, 12, 12, 12);
    layout->setSpacing(10);

    // Turn signals
    layout->addWidget(makeSectionHeading(QStringLiteral("Turn Signals (TURN_SIGNAL_STATE)")));
    auto *turnRow = new QHBoxLayout();
    const QList<QPair<int, QString>> turns = {
        {kTurnNone, QStringLiteral("Off")},
        {kTurnLeft, QStringLiteral("Left")},
        {kTurnRight, QStringLiteral("Right")},
        {kTurnBoth, QStringLiteral("Both")},
    };
    for (const auto &t : turns) {
        auto *btn = new QPushButton(t.second);
        btn->setCheckable(true);
        turnRow->addWidget(btn);
        m_turnButtons.insert(t.first, btn);
        const int code = t.first;
        const QString lbl = t.second;
        connect(btn, &QPushButton::clicked, this, [this, code, lbl]() {
            sendCommand(QStringLiteral("{\"turn_signal\":%1}").arg(code),
                        QStringLiteral("Turn signal set to %1.").arg(lbl));
        });
    }
    layout->addLayout(turnRow);

    // Hazard lights
    layout->addWidget(makeSectionHeading(QStringLiteral("Hazard Warning Flashers (HAZARD_LIGHTS_STATE)")));
    auto *hazardRow = new QHBoxLayout();
    m_hazardToggle.onBtn = new QPushButton(QStringLiteral("Hazards Active"));
    m_hazardToggle.offBtn = new QPushButton(QStringLiteral("Hazards Off"));
    m_hazardToggle.onBtn->setCheckable(true);
    m_hazardToggle.offBtn->setCheckable(true);
    hazardRow->addWidget(m_hazardToggle.onBtn);
    hazardRow->addWidget(m_hazardToggle.offBtn);
    layout->addLayout(hazardRow);
    connect(m_hazardToggle.onBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"hazard\":true}"), QStringLiteral("Hazard flashers activated."));
    });
    connect(m_hazardToggle.offBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"hazard\":false}"), QStringLiteral("Hazard flashers off."));
    });

    // Headlights
    layout->addWidget(makeSectionHeading(QStringLiteral("Headlights (HEADLIGHTS_STATE)")));
    auto *lightRow = new QHBoxLayout();
    const QList<QPair<int, QString>> lights = {
        {kLightOff, QStringLiteral("Off")},
        {kLightDrl, QStringLiteral("DRL")},
        {kLightOn, QStringLiteral("On")},
    };
    for (const auto &l : lights) {
        auto *btn = new QPushButton(l.second);
        btn->setCheckable(true);
        lightRow->addWidget(btn);
        m_headlightButtons.insert(l.first, btn);
        const int code = l.first;
        const QString lbl = l.second;
        connect(btn, &QPushButton::clicked, this, [this, code, lbl]() {
            sendCommand(QStringLiteral("{\"headlights\":%1}").arg(code),
                        QStringLiteral("Headlights set to %1.").arg(lbl));
        });
    }
    layout->addLayout(lightRow);

    // Quick warning scenarios
    layout->addWidget(makeSectionHeading(QStringLiteral("Quick Warning Scenarios")));
    auto *revPresetBtn = new QPushButton(QStringLiteral("Reverse + Hazards (RVC & Chime Test)"));
    auto *faultPresetBtn = new QPushButton(QStringLiteral("Low Tire FL + Driver Door Ajar + Hazards"));
    auto *clearPresetBtn = new QPushButton(QStringLiteral("All Clear (Park, Doors Closed, Nominal Tires)"));
    clearPresetBtn->setObjectName(QStringLiteral("primaryButton"));
    layout->addWidget(revPresetBtn);
    layout->addWidget(faultPresetBtn);
    layout->addWidget(clearPresetBtn);

    connect(revPresetBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"gear\":%1,\"speed\":5.0,\"rpm\":1100,\"hazard\":true}").arg(kGearReverse),
                    QStringLiteral("Applied Reverse + Hazards scenario."));
    });
    connect(faultPresetBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"door\":\"open\",\"tire_fl_kpa\":145.0,\"hazard\":true,\"turn_signal\":%1}").arg(kTurnBoth),
                    QStringLiteral("Applied Low Tire + Door Ajar warning scenario."));
    });
    connect(clearPresetBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"gear\":%1,\"speed\":0.0,\"rpm\":750,\"door\":\"closed\",\"door_passenger\":false,\"door_rear_left\":false,\"door_rear_right\":false,\"door_hood\":false,\"door_rear\":false,\"hazard\":false,\"turn_signal\":0,\"tire_fl_kpa\":230.0,\"tire_fr_kpa\":230.0,\"tire_rl_kpa\":230.0,\"tire_rr_kpa\":230.0}").arg(kGearPark),
                    QStringLiteral("Cleared warnings and restored nominal vehicle state."));
    });

    layout->addStretch();
    return wrapInScroll(panel);
}

QWidget *BenchWindow::buildClimateTiresTab() {
    auto *panel = new QWidget();
    auto *layout = new QVBoxLayout(panel);
    layout->setContentsMargins(12, 12, 12, 12);
    layout->setSpacing(9);

    auto addSliderControl = [&](const QString &label, double minVal, double maxVal,
                                const QString &suffix, const QString &jsonKey,
                                QDoubleSpinBox *&outSpin, QSlider *&outSlider) {
        auto *row = new QHBoxLayout();
        row->addWidget(new QLabel(label));
        outSpin = new QDoubleSpinBox();
        outSpin->setRange(minVal, maxVal);
        outSpin->setDecimals(1);
        outSpin->setSingleStep(0.5);
        outSpin->setSuffix(suffix);
        row->addStretch();
        row->addWidget(outSpin);
        outSlider = new QSlider(Qt::Horizontal);
        outSlider->setRange(qRound(minVal * 10.0), qRound(maxVal * 10.0));
        layout->addLayout(row);
        layout->addWidget(outSlider);

        QDoubleSpinBox *spinPtr = outSpin;
        QSlider *sliderPtr = outSlider;
        connect(sliderPtr, &QSlider::valueChanged, this, [this, spinPtr, jsonKey, label, suffix](int raw) {
            if (m_syncingControls) return;
            const double val = static_cast<double>(raw) / 10.0;
            m_syncingControls = true;
            spinPtr->setValue(val);
            m_syncingControls = false;
            m_lastAuxControlMs = QDateTime::currentMSecsSinceEpoch();
            sendCommand(QStringLiteral("{\"%1\":%2}").arg(jsonKey).arg(val, 0, 'f', 1),
                        QStringLiteral("%1 set to %2%3.").arg(label).arg(val, 0, 'f', 1).arg(suffix),
                        false);
        });
        connect(spinPtr, &QDoubleSpinBox::valueChanged, this, [this, sliderPtr, jsonKey, label, suffix](double val) {
            if (m_syncingControls) return;
            m_syncingControls = true;
            sliderPtr->setValue(qRound(val * 10.0));
            m_syncingControls = false;
            m_lastAuxControlMs = QDateTime::currentMSecsSinceEpoch();
            sendCommand(QStringLiteral("{\"%1\":%2}").arg(jsonKey).arg(val, 0, 'f', 1),
                        QStringLiteral("%1 set to %2%3.").arg(label).arg(val, 0, 'f', 1).arg(suffix),
                        false);
        });
    };

    layout->addWidget(makeSectionHeading(QStringLiteral("Climate Zones (HVAC_TEMPERATURE_SET)")));
    addSliderControl(QStringLiteral("Driver Zone (Row 1 L)"), 15.0, 32.0, QStringLiteral(" °C"),
                     QStringLiteral("hvac_driver_c"), m_hvacDriverSpin, m_hvacDriverSlider);
    addSliderControl(QStringLiteral("Passenger Zone (Row 1 R)"), 15.0, 32.0, QStringLiteral(" °C"),
                     QStringLiteral("hvac_passenger_c"), m_hvacPassengerSpin, m_hvacPassengerSlider);

    layout->addWidget(makeSectionHeading(QStringLiteral("Tire Pressures (TIRE_PRESSURE · kPa)")));
    addSliderControl(QStringLiteral("Front Left"), 0.0, 400.0, QStringLiteral(" kPa"),
                     QStringLiteral("tire_fl_kpa"), m_tireFlSpin, m_tireFlSlider);
    addSliderControl(QStringLiteral("Front Right"), 0.0, 400.0, QStringLiteral(" kPa"),
                     QStringLiteral("tire_fr_kpa"), m_tireFrSpin, m_tireFrSlider);
    addSliderControl(QStringLiteral("Rear Left"), 0.0, 400.0, QStringLiteral(" kPa"),
                     QStringLiteral("tire_rl_kpa"), m_tireRlSpin, m_tireRlSlider);
    addSliderControl(QStringLiteral("Rear Right"), 0.0, 400.0, QStringLiteral(" kPa"),
                     QStringLiteral("tire_rr_kpa"), m_tireRrSpin, m_tireRrSlider);

    auto *tirePresetRow = new QHBoxLayout();
    auto *nominalBtn = new QPushButton(QStringLiteral("All Nominal (230 kPa)"));
    auto *flatBtn = new QPushButton(QStringLiteral("Low FL (140 kPa)"));
    tirePresetRow->addWidget(nominalBtn);
    tirePresetRow->addWidget(flatBtn);
    layout->addLayout(tirePresetRow);
    connect(nominalBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"tire_fl_kpa\":230.0,\"tire_fr_kpa\":230.0,\"tire_rl_kpa\":230.0,\"tire_rr_kpa\":230.0}"),
                    QStringLiteral("All tires set to 230.0 kPa."));
    });
    connect(flatBtn, &QPushButton::clicked, this, [this]() {
        sendCommand(QStringLiteral("{\"tire_fl_kpa\":140.0}"),
                    QStringLiteral("Simulated low Front Left tire (140.0 kPa)."));
    });

    layout->addStretch();
    return wrapInScroll(panel);
}

QWidget *BenchWindow::buildLinkFaultsTab() {
    auto *panel = new QWidget();
    auto *layout = new QVBoxLayout(panel);
    layout->setContentsMargins(12, 12, 12, 12);
    layout->setSpacing(10);

    layout->addWidget(makeSectionHeading(QStringLiteral("Session & Continuity Controls")));
    m_periodicCheck = new QCheckBox(QStringLiteral("Periodic speed (every 200 ms)"));
    m_sourceReadyCheck = new QCheckBox(QStringLiteral("Vehicle source ready (SOURCE_STATUS)"));
    m_linkUpCheck = new QCheckBox(QStringLiteral("Serial traffic (uncheck for timeout)"));
    m_fragmentCheck = new QCheckBox(QStringLiteral("Fragment writes (32-byte chunks)"));
    layout->addWidget(m_periodicCheck);
    layout->addWidget(m_sourceReadyCheck);
    layout->addWidget(m_linkUpCheck);
    layout->addWidget(m_fragmentCheck);

    auto *toolsRow = new QHBoxLayout();
    m_heartbeatBtn = new QPushButton(QStringLiteral("Send heartbeat"));
    m_attachBtn = new QPushButton(QStringLiteral("Detach PTY"));
    toolsRow->addWidget(m_heartbeatBtn);
    toolsRow->addWidget(m_attachBtn);
    layout->addLayout(toolsRow);

    layout->addWidget(makeSectionHeading(QStringLiteral("Wire Fault Injection")));
    auto *faultRow = new QHBoxLayout();
    m_faultCombo = new QComboBox();
    m_faultCombo->addItem(QStringLiteral("Bad CRC"), QStringLiteral("crc"));
    m_faultCombo->addItem(QStringLiteral("Sequence gap"), QStringLiteral("gap"));
    m_faultCombo->addItem(QStringLiteral("Invalid boolean"), QStringLiteral("payload"));
    m_faultCombo->addItem(QStringLiteral("Oversized record"), QStringLiteral("oversize"));
    m_injectBtn = new QPushButton(QStringLiteral("Inject"));
    faultRow->addWidget(m_faultCombo, 1);
    faultRow->addWidget(m_injectBtn);
    layout->addLayout(faultRow);

    layout->addStretch();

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

    return wrapInScroll(panel);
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
        QLabel#sectionHeading {
            font-size: 12px;
            font-weight: 700;
            color: #9cb2c0;
            padding-top: 4px;
        }
        QLabel#meterTitle {
            font-size: 12px;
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
            font-size: 10px;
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
            padding: 2px 8px;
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
            padding: 5px 9px;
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
            padding: 4px 8px;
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
            padding: 6px 10px;
            border-top-left-radius: 5px;
            border-top-right-radius: 5px;
            font-weight: 600;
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
    } else if (valueTone == QStringLiteral("error")) {
        valueLabel->setStyleSheet(QStringLiteral("color: #ef4444;"));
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
        m_receiverDesc->setText(QStringLiteral("Streaming VHAL profile over QEMU USB-Serial chardev (live Cluster UI runs in VM)"));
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
        m_adapterLabel->setText(QStringLiteral("ProtoStar Bench Simulator · sim.vhal · QEMU (%1)").arg(device));
    } else {
        m_adapterLabel->setText(connected ? QStringLiteral("Adapter details unavailable")
                                          : QStringLiteral("Waiting for manifest"));
    }

    const QJsonObject signalsObj = state.value(QStringLiteral("signals")).toObject();
    struct WireFallback {
        QString status;
        QString tone;
        QString text;
        QString valTone;
    };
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

    readMeter(QStringLiteral("vehicle.speed"), m_speedStatus, m_speedValue,
              [](const QJsonValue &v) -> QPair<QString, QString> {
                  return {QStringLiteral("%1 km/h").arg(v.toDouble(), 0, 'f', 1), QStringLiteral("quiet")};
              },
              [&]() -> WireFallback {
                  if (simPaused) {
                      return {QStringLiteral("Paused TX"), QStringLiteral("warning"), QStringLiteral("—"), QStringLiteral("quiet")};
                  }
                  return {QStringLiteral("Wire TX"), QStringLiteral("good"),
                          QStringLiteral("%1 km/h").arg(input.value(QStringLiteral("speed")).toDouble(), 0, 'f', 1),
                          QStringLiteral("quiet")};
              });

    readMeter(QStringLiteral("engine.rpm"), m_rpmStatus, m_rpmValue,
              [](const QJsonValue &v) -> QPair<QString, QString> {
                  return {QStringLiteral("%1 rpm").arg(QLocale().toString(v.toInteger())), QStringLiteral("quiet")};
              },
              [&]() -> WireFallback {
                  return {QStringLiteral("Wire TX"), QStringLiteral("good"),
                          QStringLiteral("%1 rpm").arg(QLocale().toString(input.value(QStringLiteral("rpm")).toInteger())),
                          QStringLiteral("quiet")};
              });

    const int gearCode = input.value(QStringLiteral("gear")).toInt(kGearPark);
    readMeter(QStringLiteral("transmission.gear"), m_gearStatus, m_gearValue,
              [](const QJsonValue &v) -> QPair<QString, QString> {
                  const int g = v.toInt();
                  return {gearLabel(g), g == kGearReverse ? QStringLiteral("warning") : QStringLiteral("quiet")};
              },
              [&]() -> WireFallback {
                  return {QStringLiteral("Wire TX"), QStringLiteral("good"),
                          gearLabel(gearCode),
                          gearCode == kGearReverse ? QStringLiteral("warning") : QStringLiteral("quiet")};
              });

    // Aggregate Doors & Locks summary card
    const bool drvOpen = input.value(QStringLiteral("door")).toString() == QStringLiteral("open");
    const bool passOpen = input.value(QStringLiteral("door_passenger")).toBool();
    const bool rlOpen = input.value(QStringLiteral("door_rear_left")).toBool();
    const bool rrOpen = input.value(QStringLiteral("door_rear_right")).toBool();
    const bool hoodOpen = input.value(QStringLiteral("door_hood")).toBool();
    const bool rearOpen = input.value(QStringLiteral("door_rear")).toBool();
    const int openCount = int(drvOpen) + int(passOpen) + int(rlOpen) + int(rrOpen) + int(hoodOpen) + int(rearOpen);
    const bool drvLocked = input.value(QStringLiteral("lock")).toString() == QStringLiteral("locked");
    if ((connected && sourceReadyState) || (!hasState && wireActive && simSourceReady)) {
        const QString txt = openCount > 0
            ? QStringLiteral("%1 Open").arg(openCount)
            : (drvLocked ? QStringLiteral("Closed · Locked") : QStringLiteral("Closed · Open"));
        setMeterState(m_doorsStatus, m_doorsValue,
                      connected ? QStringLiteral("Current") : QStringLiteral("Wire TX"),
                      openCount > 0 ? QStringLiteral("warning") : QStringLiteral("good"),
                      openCount > 0 ? QStringLiteral("%1 Ajar").arg(openCount)
                                    : (drvLocked ? QStringLiteral("Locked") : QStringLiteral("Unlocked")),
                      openCount > 0 ? QStringLiteral("warning") : QStringLiteral("quiet"));
        Q_UNUSED(txt);
    } else {
        setMeterState(m_doorsStatus, m_doorsValue, QStringLiteral("Unavailable"), QStringLiteral("quiet"),
                      QStringLiteral("—"), QStringLiteral("quiet"));
    }

    // Aggregate Lights & Warnings summary card
    const int turnCode = input.value(QStringLiteral("turn_signal")).toInt(kTurnNone);
    const bool hazardOn = input.value(QStringLiteral("hazard")).toBool();
    const int lightCode = input.value(QStringLiteral("headlights")).toInt(kLightOff);
    if ((connected && sourceReadyState) || (!hasState && wireActive && simSourceReady)) {
        const QString warnTxt = hazardOn
            ? QStringLiteral("HAZARDS")
            : (turnCode != kTurnNone ? QStringLiteral("Turn %1").arg(turnLabel(turnCode))
                                     : QStringLiteral("Lights %1").arg(lightLabel(lightCode)));
        setMeterState(m_warningsStatus, m_warningsValue,
                      connected ? QStringLiteral("Current") : QStringLiteral("Wire TX"),
                      hazardOn ? QStringLiteral("error") : (turnCode != kTurnNone ? QStringLiteral("warning") : QStringLiteral("good")),
                      warnTxt,
                      hazardOn ? QStringLiteral("error") : (turnCode != kTurnNone ? QStringLiteral("warning") : QStringLiteral("quiet")));
    } else {
        setMeterState(m_warningsStatus, m_warningsValue, QStringLiteral("Unavailable"), QStringLiteral("quiet"),
                      QStringLiteral("—"), QStringLiteral("quiet"));
    }

    // Aggregate Energy & Tires summary card
    const double fuelPct = input.value(QStringLiteral("fuel_level")).toDouble(75.0);
    const double evPct = input.value(QStringLiteral("ev_battery_level")).toDouble(82.0);
    const double minTire = qMin(
        qMin(input.value(QStringLiteral("tire_fl_kpa")).toDouble(230.0),
             input.value(QStringLiteral("tire_fr_kpa")).toDouble(230.0)),
        qMin(input.value(QStringLiteral("tire_rl_kpa")).toDouble(230.0),
             input.value(QStringLiteral("tire_rr_kpa")).toDouble(230.0)));
    if ((connected && sourceReadyState) || (!hasState && wireActive && simSourceReady)) {
        const bool lowTire = minTire < 190.0;
        setMeterState(m_energyStatus, m_energyValue,
                      lowTire ? QStringLiteral("Low TPMS") : (connected ? QStringLiteral("Current") : QStringLiteral("Wire TX")),
                      lowTire ? QStringLiteral("warning") : QStringLiteral("good"),
                      lowTire ? QStringLiteral("%1 kPa").arg(minTire, 0, 'f', 0)
                              : QStringLiteral("F %1% · EV %2%").arg(fuelPct, 0, 'f', 0).arg(evPct, 0, 'f', 0),
                      lowTire ? QStringLiteral("warning") : QStringLiteral("quiet"));
    } else {
        setMeterState(m_energyStatus, m_energyValue, QStringLiteral("Unavailable"), QStringLiteral("quiet"),
                      QStringLiteral("—"), QStringLiteral("quiet"));
    }

    // Sync controls across all tabs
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
    for (auto it = m_gearButtons.begin(); it != m_gearButtons.end(); ++it) {
        it.value()->setChecked(it.key() == gearCode);
    }

    const bool syncAux = (nowMs - m_lastAuxControlMs > kSliderSyncGraceMs);
    auto syncTenths = [&](QDoubleSpinBox *spin, QSlider *slider, double val) {
        if (syncAux && !slider->isSliderDown() && !spin->hasFocus()) {
            spin->setValue(val);
            slider->setValue(qRound(val * 10.0));
        }
    };
    syncTenths(m_fuelSpin, m_fuelSlider, fuelPct);
    syncTenths(m_evSpin, m_evSlider, evPct);
    syncTenths(m_hvacDriverSpin, m_hvacDriverSlider, input.value(QStringLiteral("hvac_driver_c")).toDouble(21.5));
    syncTenths(m_hvacPassengerSpin, m_hvacPassengerSlider, input.value(QStringLiteral("hvac_passenger_c")).toDouble(21.5));
    syncTenths(m_tireFlSpin, m_tireFlSlider, input.value(QStringLiteral("tire_fl_kpa")).toDouble(230.0));
    syncTenths(m_tireFrSpin, m_tireFrSlider, input.value(QStringLiteral("tire_fr_kpa")).toDouble(230.0));
    syncTenths(m_tireRlSpin, m_tireRlSlider, input.value(QStringLiteral("tire_rl_kpa")).toDouble(230.0));
    syncTenths(m_tireRrSpin, m_tireRrSlider, input.value(QStringLiteral("tire_rr_kpa")).toDouble(230.0));

    auto syncPair = [](TogglePair &p, bool stateOn) {
        p.onBtn->setChecked(stateOn);
        p.offBtn->setChecked(!stateOn);
    };
    syncPair(m_doorDriver, drvOpen);
    syncPair(m_doorPassenger, passOpen);
    syncPair(m_doorRearLeft, rlOpen);
    syncPair(m_doorRearRight, rrOpen);
    syncPair(m_doorHood, hoodOpen);
    syncPair(m_doorRear, rearOpen);
    syncPair(m_lockDriver, drvLocked);
    syncPair(m_lockPassenger, input.value(QStringLiteral("lock_passenger")).toBool());
    syncPair(m_lockRearLeft, input.value(QStringLiteral("lock_rear_left")).toBool());
    syncPair(m_lockRearRight, input.value(QStringLiteral("lock_rear_right")).toBool());

    for (auto it = m_turnButtons.begin(); it != m_turnButtons.end(); ++it) {
        it.value()->setChecked(it.key() == turnCode);
    }
    syncPair(m_hazardToggle, hazardOn);
    for (auto it = m_headlightButtons.begin(); it != m_headlightButtons.end(); ++it) {
        it.value()->setChecked(it.key() == lightCode);
    }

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
