import QtQuick
import QtQuick.Window

Window {
    visible: true
    width: 800
    height: 420
    title: "Cluster"
    flags: Qt.Window | Qt.FramelessWindowHint
    // Both left driver gauges and right trusted ClusterWidget slot render natively inside starship-shell.
    color: "#ffffff"

    Item {
        id: root
        anchors.fill: parent

        property real widgetOpen: clusterModel.widgetActive ? 1.0 : 0.0
        Behavior on widgetOpen {
            NumberAnimation {
                duration: 220
                easing.type: Easing.InOutCubic
            }
        }

        function formatMs(ms) {
            var totalSec = Math.max(0, Math.floor((ms || 0) / 1000));
            var mins = Math.floor(totalSec / 60);
            var secs = totalSec % 60;
            return mins + ":" + (secs < 10 ? "0" : "") + secs;
        }

        function formatDistance(meters) {
            var m = Math.max(0, Number(meters || 0));
            if (m >= 1000) {
                return (m / 1000.0).toFixed(1) + " km";
            }
            return Math.round(m) + " m";
        }

        function maneuverGlyph(maneuver) {
            var key = String(maneuver || "").toLowerCase();
            if (key.indexOf("left") >= 0 && key.indexOf("merge") >= 0) return "↖";
            if (key.indexOf("right") >= 0 && key.indexOf("merge") >= 0) return "↗";
            if (key.indexOf("left") >= 0) return "↰";
            if (key.indexOf("right") >= 0) return "↱";
            if (key.indexOf("uturn") >= 0 || key.indexOf("u_turn") >= 0) return "↶";
            if (key.indexOf("roundabout") >= 0) return "↻";
            if (key.indexOf("arrive") >= 0 || key.indexOf("destination") >= 0) return "◎";
            return "↑";
        }

        property real targetSpeed: 0.0
        property real displaySpeed: 0.0
        property real smoothedAccel: 0.0
        property real needleAngle: 0.0
        property bool hasInitializedSpeed: false

        Connections {
            target: clusterModel
            function onChanged() {
                if (clusterModel.speedValid) {
                    var v = Math.max(0.0, clusterModel.speedKmh);
                    if (!root.hasInitializedSpeed) {
                        root.displaySpeed = v;
                        root.hasInitializedSpeed = true;
                    }
                    root.targetSpeed = v;
                } else if (!clusterModel.speedStale) {
                    root.targetSpeed = 0.0;
                }
            }
        }

        FrameAnimation {
            running: Math.abs(root.targetSpeed - root.displaySpeed) > 0.001
                  || Math.abs(root.smoothedAccel) > 0.01
                  || Math.abs(root.needleAngle) > 0.02
            onTriggered: {
                var dt = frameTime;
                if (dt <= 0.0 || dt > 0.2) {
                    dt = 0.016;
                }
                var diff = root.targetSpeed - root.displaySpeed;
                var speedAlpha = 1.0 - Math.exp(-dt / 0.14);
                var prevDisplay = root.displaySpeed;
                if (Math.abs(diff) < 0.005) {
                    root.displaySpeed = root.targetSpeed;
                } else {
                    root.displaySpeed = root.displaySpeed + diff * speedAlpha;
                }

                var instAccel = (root.displaySpeed - prevDisplay) / dt;
                var accelTau = Math.abs(instAccel) > Math.abs(root.smoothedAccel) ? 0.09 : 0.16;
                var accelAlpha = 1.0 - Math.exp(-dt / accelTau);
                root.smoothedAccel = root.smoothedAccel + (instAccel - root.smoothedAccel) * accelAlpha;
                if (Math.abs(root.smoothedAccel) < 0.03 && Math.abs(diff) < 0.01) {
                    root.smoothedAccel = 0.0;
                    root.needleAngle = 0.0;
                } else {
                    // Positive accel -> needle points UP (negative screen angle) toward higher numbers.
                    // Negative accel (braking) -> needle points DOWN (positive screen angle) toward lower numbers.
                    // Consistent speed / coasting / stopped -> needle sits in center (0 deg).
                    var x = root.smoothedAccel / 20.0;
                    root.needleAngle = -39.0 * (x / Math.sqrt(1.0 + x * x));
                }
            }
        }

        property int driverW: Math.round(width * 0.50)

        // Left 50%: white cluster with animated speedometer above non-speed telemetry
        Rectangle {
            id: driverPane
            anchors.top: parent.top
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            width: root.driverW
            color: "#ffffff"
            clip: true

            Rectangle {
                anchors.top: parent.top
                anchors.bottom: parent.bottom
                anchors.right: parent.right
                width: 1
                color: "#e5e7eb"
                z: 10
            }

            // Upper zone: Animated circular speedometer
            Item {
                id: speedZone
                anchors.top: parent.top
                anchors.left: parent.left
                anchors.right: parent.right
                height: Math.round(parent.height * 0.68)
                clip: true

                // Extend the circular arc slightly past top/bottom bounds so numbers spawn off-screen and scroll cleanly into view.
                property real ringRadius: Math.max(80.0, Math.min(height * 0.56, width * 0.62))
                property real dialScale: ringRadius / 215.0
                property real cx: 3.5 * dialScale
                property real cy: height * 0.50
                property real degPerUnit: 7.4
                property real focusAngle: root.needleAngle * 1.25

                // Rotating radial tick marks between each 5-unit step (2.5, 7.5, 12.5, ..., 237.5)
                Repeater {
                    model: 48
                    delegate: Item {
                        required property int index
                        property real tickVal: index * 5 + 2.5
                        property real angDeg: (root.displaySpeed - tickVal) * speedZone.degPerUnit
                        visible: Math.abs(angDeg) < 118.0

                        property real dist: angDeg - speedZone.focusAngle
                        property real prox: Math.exp(-(dist * dist) / (2.0 * 40.0 * 40.0))
                        property real tickLen: 38.0 * speedZone.dialScale
                        property real tickThick: (2.4 + 0.9 * prox) * speedZone.dialScale
                        property real rMid: speedZone.ringRadius
                        property real angRad: angDeg * Math.PI / 180.0

                        x: speedZone.cx + rMid * Math.cos(angRad) - tickLen * 0.5
                        y: speedZone.cy + rMid * Math.sin(angRad) - tickThick * 0.5
                        width: tickLen
                        height: tickThick
                        rotation: angDeg
                        opacity: clusterModel.speedStale ? 0.40 : 1.0

                        Rectangle {
                            anchors.fill: parent
                            radius: height * 0.5
                            color: "#111111"
                            antialiasing: true
                        }
                    }
                }

                // Rotating upright speed numbers in uniform increments of 5 (0, 5, 10, 15, ..., 240)
                Repeater {
                    model: 49
                    delegate: Text {
                        required property int index
                        property int numVal: index * 5
                        property real angDeg: (root.displaySpeed - numVal) * speedZone.degPerUnit
                        visible: Math.abs(angDeg) < 120.0

                        property real dist: angDeg - speedZone.focusAngle
                        property real prox: Math.exp(-(dist * dist) / (2.0 * 40.0 * 40.0))
                        property int rawWght: Math.round((280.0 + 420.0 * prox) / 10.0) * 10

                        property real angRad: angDeg * Math.PI / 180.0
                        property real extraR: numVal >= 100 ? (10.0 * speedZone.dialScale) : 0.0
                        property real rNum: speedZone.ringRadius + extraR

                        x: speedZone.cx + rNum * Math.cos(angRad) - width * 0.5
                        y: speedZone.cy + rNum * Math.sin(angRad) - height * 0.5

                        text: numVal.toString()
                        color: "#111111"
                        opacity: clusterModel.speedStale ? 0.40 : 1.0

                        font.family: alloFontFamily
                        font.pixelSize: Math.max(12, Math.round((35.0 + 12.0 * prox) * speedZone.dialScale))
                        font.variableAxes: ({ "wght": rawWght, "opsz": 32, "ROND": 100 })
                    }
                }

                // Dynamic acceleration/braking needle
                Canvas {
                    id: needleCanvas
                    property real tipLength: Math.max(40.0, speedZone.ringRadius - 42.0 * speedZone.dialScale)
                    property real halfBase: 10.5 * speedZone.dialScale

                    x: speedZone.cx
                    y: speedZone.cy - height * 0.5
                    width: Math.max(10, Math.ceil(tipLength + 4))
                    height: Math.max(10, Math.ceil(halfBase * 2.0 + 6))
                    antialiasing: true
                    opacity: clusterModel.speedStale ? 0.40 : 1.0

                    transform: Rotation {
                        origin.x: 0
                        origin.y: needleCanvas.height * 0.5
                        angle: root.needleAngle
                    }

                    onWidthChanged: requestPaint()
                    onHeightChanged: requestPaint()

                    onPaint: {
                        var ctx = getContext("2d");
                        ctx.reset();
                        var midY = height * 0.5;
                        ctx.fillStyle = "#111111";
                        ctx.beginPath();
                        ctx.moveTo(0, midY - halfBase);
                        ctx.lineTo(tipLength, midY);
                        ctx.lineTo(0, midY + halfBase);
                        ctx.closePath();
                        ctx.fill();
                    }
                }

                // Center pivot half-circle
                Rectangle {
                    width: 47.0 * speedZone.dialScale
                    height: width
                    radius: width * 0.5
                    x: speedZone.cx - width * 0.5
                    y: speedZone.cy - height * 0.5
                    color: "#303030"
                    antialiasing: true
                    opacity: clusterModel.speedStale ? 0.40 : 1.0
                }
            }

            // Lower zone: Non-speed related numbers & vehicle status below speedometer
            Item {
                id: telemetryZone
                anchors.top: speedZone.bottom
                anchors.bottom: parent.bottom
                anchors.left: parent.left
                anchors.right: parent.right

                Rectangle {
                    anchors.top: parent.top
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.leftMargin: 20
                    anchors.rightMargin: 20
                    height: 1
                    color: "#e5e7eb"
                }

                Column {
                    anchors.verticalCenter: parent.verticalCenter
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.leftMargin: 22
                    anchors.rightMargin: 22
                    spacing: Math.max(6, Math.round(telemetryZone.height * 0.06))

                    Row {
                        width: parent.width
                        spacing: 12

                        Column {
                            width: (parent.width - 24) / 3
                            spacing: 2
                            Text {
                                width: parent.width
                                text: "ENGINE"
                                color: "#6b7280"
                                font.family: alloFontFamily
                                font.pixelSize: Math.max(9, Math.round(driverPane.height * 0.017))
                                font.variableAxes: ({ "wght": 600, "opsz": 10, "ROND": 100 })
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: clusterModel.rpm
                                color: "#111111"
                                font.family: alloFontFamily
                                font.pixelSize: Math.max(12, Math.round(driverPane.height * 0.028))
                                font.variableAxes: ({ "wght": 600, "opsz": 18, "ROND": 100 })
                                wrapMode: Text.WordWrap
                            }
                        }

                        Column {
                            width: (parent.width - 24) / 3
                            spacing: 2
                            Text {
                                width: parent.width
                                text: "DOOR"
                                color: "#6b7280"
                                font.family: alloFontFamily
                                font.pixelSize: Math.max(9, Math.round(driverPane.height * 0.017))
                                font.variableAxes: ({ "wght": 600, "opsz": 10, "ROND": 100 })
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: clusterModel.door
                                color: clusterModel.doorOpen ? "#d97706" : "#111111"
                                font.family: alloFontFamily
                                font.pixelSize: Math.max(12, Math.round(driverPane.height * 0.028))
                                font.variableAxes: ({ "wght": 600, "opsz": 18, "ROND": 100 })
                                wrapMode: Text.WordWrap
                            }
                        }

                        Column {
                            width: (parent.width - 24) / 3
                            spacing: 2
                            Text {
                                width: parent.width
                                text: "LOCK"
                                color: "#6b7280"
                                font.family: alloFontFamily
                                font.pixelSize: Math.max(9, Math.round(driverPane.height * 0.017))
                                font.variableAxes: ({ "wght": 600, "opsz": 10, "ROND": 100 })
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: clusterModel.driverLock
                                color: "#111111"
                                font.family: alloFontFamily
                                font.pixelSize: Math.max(12, Math.round(driverPane.height * 0.028))
                                font.variableAxes: ({ "wght": 600, "opsz": 18, "ROND": 100 })
                                wrapMode: Text.WordWrap
                            }
                        }
                    }

                    Rectangle {
                        width: parent.width
                        height: 1
                        color: "#f1f5f9"
                    }

                    Column {
                        width: parent.width
                        spacing: 2

                        Text {
                            width: parent.width
                            text: clusterModel.feedStatus
                                + (clusterModel.adapter.length > 0 ? " · " + clusterModel.adapter : "")
                            color: "#4b5563"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(10, Math.round(driverPane.height * 0.020))
                            font.variableAxes: ({ "wght": 500, "opsz": 14, "ROND": 100 })
                            elide: Text.ElideRight
                        }
                        Text {
                            width: parent.width
                            visible: clusterModel.details.length > 0
                            text: clusterModel.details
                            color: "#6b7280"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(9, Math.round(driverPane.height * 0.017))
                            font.variableAxes: ({ "wght": 400, "opsz": 12, "ROND": 100 })
                            elide: Text.ElideRight
                        }
                        Text {
                            width: parent.width
                            visible: clusterModel.capabilities.length > 0
                            text: clusterModel.capabilities
                            color: "#9ca3af"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(9, Math.round(driverPane.height * 0.015))
                            font.variableAxes: ({ "wght": 400, "opsz": 10, "ROND": 100 })
                            elide: Text.ElideRight
                        }
                    }
                }
            }
        }

        // Right 50%: Zero-untrusted-code ClusterWidget presentation slot.
        // Stays opaque white when idle and fades smoothly to reveal trusted native cards
        // (Mode A: NowPlaying / TurnByTurn / StatusCard) or validated pixel frames (Mode B).
        Rectangle {
            id: widgetPane
            anchors.top: parent.top
            anchors.bottom: parent.bottom
            anchors.left: driverPane.right
            anchors.right: parent.right
            color: "#ffffff"
            clip: true

            property var card: clusterModel.widgetCard || ({})

            Item {
                id: widgetStage
                anchors.fill: parent
                anchors.margins: 22
                visible: root.widgetOpen > 0.005
                opacity: root.widgetOpen

                function publishGeometry() {
                    var innerW = Math.round(width - 8);
                    var innerH = Math.round(height - 8);
                    if (innerW > 0 && innerH > 0) {
                        var dpr = Screen.devicePixelRatio > 0 ? Screen.devicePixelRatio : 1.0;
                        clusterModel.reportSlotGeometry(innerW, innerH, dpr);
                    }
                }
                Component.onCompleted: publishGeometry()
                onWidthChanged: publishGeometry()
                onHeightChanged: publishGeometry()
                Connections {
                    target: Screen
                    function onDevicePixelRatioChanged() {
                        widgetStage.publishGeometry();
                    }
                }

                // Mode A1: Trusted NowPlaying native card template
                Rectangle {
                    anchors.fill: parent
                    visible: clusterModel.widgetMode === "now_playing"
                    radius: 20
                    color: "#f8fafc"
                    border.color: "#e2e8f0"
                    border.width: 1

                    Column {
                        anchors.fill: parent
                        anchors.margins: 24
                        spacing: 14

                        Row {
                            width: parent.width
                            spacing: 10

                            Rectangle {
                                width: npBadgeText.implicitWidth + 18
                                height: 26
                                radius: 13
                                color: widgetPane.card.playing ? "#dcfce7" : "#f1f5f9"
                                Text {
                                    id: npBadgeText
                                    anchors.centerIn: parent
                                    text: widgetPane.card.playing ? "NOW PLAYING" : "PAUSED"
                                    textFormat: Text.PlainText
                                    color: widgetPane.card.playing ? "#166534" : "#475569"
                                    font.family: alloFontFamily
                                    font.pixelSize: 11
                                    font.variableAxes: ({ "wght": 650, "opsz": 12, "ROND": 100 })
                                }
                            }

                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                width: parent.width - npBadgeText.implicitWidth - 28
                                text: clusterModel.widgetId
                                textFormat: Text.PlainText
                                color: "#94a3b8"
                                font.family: alloFontFamily
                                font.pixelSize: 11
                                elide: Text.ElideRight
                                horizontalAlignment: Text.AlignRight
                            }
                        }

                        Item { width: 1; height: 6 }

                        Text {
                            width: parent.width
                            text: widgetPane.card.title || ""
                            textFormat: Text.PlainText
                            color: "#0f172a"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(20, Math.round(widgetPane.height * 0.068))
                            font.variableAxes: ({ "wght": 700, "opsz": 28, "ROND": 100 })
                            wrapMode: Text.WordWrap
                            maximumLineCount: 2
                            elide: Text.ElideRight
                        }

                        Text {
                            width: parent.width
                            visible: (widgetPane.card.artist || "").length > 0
                            text: widgetPane.card.artist || ""
                            textFormat: Text.PlainText
                            color: "#334155"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(14, Math.round(widgetPane.height * 0.042))
                            font.variableAxes: ({ "wght": 550, "opsz": 18, "ROND": 100 })
                            elide: Text.ElideRight
                        }

                        Text {
                            width: parent.width
                            visible: (widgetPane.card.album || "").length > 0
                            text: widgetPane.card.album || ""
                            textFormat: Text.PlainText
                            color: "#64748b"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(12, Math.round(widgetPane.height * 0.032))
                            font.variableAxes: ({ "wght": 450, "opsz": 14, "ROND": 100 })
                            elide: Text.ElideRight
                        }

                        Item { width: 1; height: 8 }

                        Column {
                            width: parent.width
                            spacing: 6

                            property real durationMs: Number(widgetPane.card.duration_ms || 0)
                            property real progressMs: Number(widgetPane.card.progress_ms || 0)
                            property real progressFrac: durationMs > 0
                                ? Math.max(0.0, Math.min(1.0, progressMs / durationMs))
                                : 0.0

                            Rectangle {
                                width: parent.width
                                height: 8
                                radius: 4
                                color: "#e2e8f0"

                                Rectangle {
                                    width: Math.round(parent.width * parent.parent.progressFrac)
                                    height: parent.height
                                    radius: 4
                                    color: "#0f172a"
                                    Behavior on width {
                                        NumberAnimation { duration: 180; easing.type: Easing.OutCubic }
                                    }
                                }
                            }

                            Row {
                                width: parent.width
                                Text {
                                    width: parent.width * 0.5
                                    text: root.formatMs(widgetPane.card.progress_ms)
                                    textFormat: Text.PlainText
                                    color: "#475569"
                                    font.family: alloFontFamily
                                    font.pixelSize: 12
                                    font.variableAxes: ({ "wght": 550, "opsz": 12, "ROND": 100 })
                                }
                                Text {
                                    width: parent.width * 0.5
                                    horizontalAlignment: Text.AlignRight
                                    text: root.formatMs(widgetPane.card.duration_ms)
                                    textFormat: Text.PlainText
                                    color: "#64748b"
                                    font.family: alloFontFamily
                                    font.pixelSize: 12
                                    font.variableAxes: ({ "wght": 500, "opsz": 12, "ROND": 100 })
                                }
                            }
                        }
                    }
                }

                // Mode A2: Trusted TurnByTurn native card template
                Rectangle {
                    anchors.fill: parent
                    visible: clusterModel.widgetMode === "turn_by_turn"
                    radius: 20
                    color: "#f8fafc"
                    border.color: "#cbd5e1"
                    border.width: 1

                    Column {
                        anchors.fill: parent
                        anchors.margins: 24
                        spacing: 14

                        Row {
                            width: parent.width
                            spacing: 10
                            Rectangle {
                                width: tbtBadge.implicitWidth + 18
                                height: 26
                                radius: 13
                                color: "#dbeafe"
                                Text {
                                    id: tbtBadge
                                    anchors.centerIn: parent
                                    text: "NAVIGATION"
                                    textFormat: Text.PlainText
                                    color: "#1d4ed8"
                                    font.family: alloFontFamily
                                    font.pixelSize: 11
                                    font.variableAxes: ({ "wght": 650, "opsz": 12, "ROND": 100 })
                                }
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                width: parent.width - tbtBadge.implicitWidth - 28
                                text: clusterModel.widgetId
                                textFormat: Text.PlainText
                                color: "#94a3b8"
                                font.family: alloFontFamily
                                font.pixelSize: 11
                                elide: Text.ElideRight
                                horizontalAlignment: Text.AlignRight
                            }
                        }

                        Row {
                            width: parent.width
                            spacing: 18

                            Rectangle {
                                width: Math.max(72, Math.round(widgetPane.height * 0.22))
                                height: width
                                radius: 18
                                color: "#0f172a"

                                Text {
                                    anchors.centerIn: parent
                                    text: root.maneuverGlyph(widgetPane.card.maneuver)
                                    textFormat: Text.PlainText
                                    color: "#ffffff"
                                    font.pixelSize: Math.round(parent.width * 0.56)
                                    font.bold: true
                                }
                            }

                            Column {
                                anchors.verticalCenter: parent.verticalCenter
                                width: parent.width - Math.max(72, Math.round(widgetPane.height * 0.22)) - 18
                                spacing: 4

                                Text {
                                    width: parent.width
                                    text: root.formatDistance(widgetPane.card.distance_meters)
                                    textFormat: Text.PlainText
                                    color: "#0f172a"
                                    font.family: alloFontFamily
                                    font.pixelSize: Math.max(26, Math.round(widgetPane.height * 0.09))
                                    font.variableAxes: ({ "wght": 700, "opsz": 32, "ROND": 100 })
                                    elide: Text.ElideRight
                                }
                                Text {
                                    width: parent.width
                                    text: String(widgetPane.card.maneuver || "").replace(/_/g, " ").toUpperCase()
                                    textFormat: Text.PlainText
                                    color: "#2563eb"
                                    font.family: alloFontFamily
                                    font.pixelSize: 12
                                    font.variableAxes: ({ "wght": 650, "opsz": 12, "ROND": 100 })
                                    elide: Text.ElideRight
                                }
                            }
                        }

                        Text {
                            width: parent.width
                            text: widgetPane.card.instruction || ""
                            textFormat: Text.PlainText
                            color: "#111827"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(16, Math.round(widgetPane.height * 0.052))
                            font.variableAxes: ({ "wght": 650, "opsz": 22, "ROND": 100 })
                            wrapMode: Text.WordWrap
                            maximumLineCount: 2
                            elide: Text.ElideRight
                        }

                        Rectangle {
                            visible: (widgetPane.card.street_name || "").length > 0
                            width: Math.min(parent.width, streetLabel.implicitWidth + 24)
                            height: 32
                            radius: 10
                            color: "#e2e8f0"
                            Text {
                                id: streetLabel
                                anchors.centerIn: parent
                                text: widgetPane.card.street_name || ""
                                textFormat: Text.PlainText
                                color: "#1e293b"
                                font.family: alloFontFamily
                                font.pixelSize: 13
                                font.variableAxes: ({ "wght": 600, "opsz": 14, "ROND": 100 })
                                elide: Text.ElideRight
                            }
                        }
                    }
                }

                // Mode A3: Trusted StatusCard native card template
                Rectangle {
                    anchors.fill: parent
                    visible: clusterModel.widgetMode === "status_card"
                    radius: 20
                    color: "#f8fafc"
                    border.color: "#e2e8f0"
                    border.width: 1

                    Column {
                        anchors.fill: parent
                        anchors.margins: 24
                        spacing: 12

                        Row {
                            width: parent.width
                            spacing: 10
                            Rectangle {
                                visible: (widgetPane.card.badge || "").length > 0
                                width: stBadge.implicitWidth + 18
                                height: 26
                                radius: 13
                                color: "#e0f2fe"
                                Text {
                                    id: stBadge
                                    anchors.centerIn: parent
                                    text: widgetPane.card.badge || ""
                                    textFormat: Text.PlainText
                                    color: "#0369a1"
                                    font.family: alloFontFamily
                                    font.pixelSize: 11
                                    font.variableAxes: ({ "wght": 650, "opsz": 12, "ROND": 100 })
                                }
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                width: parent.width - ((widgetPane.card.badge || "").length > 0 ? stBadge.implicitWidth + 28 : 0)
                                text: clusterModel.widgetId
                                textFormat: Text.PlainText
                                color: "#94a3b8"
                                font.family: alloFontFamily
                                font.pixelSize: 11
                                elide: Text.ElideRight
                                horizontalAlignment: Text.AlignRight
                            }
                        }

                        Text {
                            width: parent.width
                            text: widgetPane.card.title || ""
                            textFormat: Text.PlainText
                            color: "#0f172a"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(20, Math.round(widgetPane.height * 0.064))
                            font.variableAxes: ({ "wght": 700, "opsz": 26, "ROND": 100 })
                            elide: Text.ElideRight
                        }

                        Text {
                            width: parent.width
                            visible: (widgetPane.card.subtitle || "").length > 0
                            text: widgetPane.card.subtitle || ""
                            textFormat: Text.PlainText
                            color: "#475569"
                            font.family: alloFontFamily
                            font.pixelSize: Math.max(12, Math.round(widgetPane.height * 0.034))
                            font.variableAxes: ({ "wght": 500, "opsz": 14, "ROND": 100 })
                            elide: Text.ElideRight
                        }

                        Rectangle {
                            width: parent.width
                            height: 1
                            color: "#e2e8f0"
                        }

                        Grid {
                            width: parent.width
                            columns: 2
                            columnSpacing: 12
                            rowSpacing: 10

                            Repeater {
                                model: widgetPane.card.items || []
                                delegate: Rectangle {
                                    required property var modelData
                                    width: Math.max(80, (parent.width - 12) / 2)
                                    height: 52
                                    radius: 12
                                    color: "#ffffff"
                                    border.color: "#e2e8f0"
                                    border.width: 1

                                    Column {
                                        anchors.verticalCenter: parent.verticalCenter
                                        anchors.left: parent.left
                                        anchors.right: parent.right
                                        anchors.leftMargin: 12
                                        anchors.rightMargin: 12
                                        spacing: 2
                                        Text {
                                            width: parent.width
                                            text: (modelData && modelData.length > 0) ? String(modelData[0]).toUpperCase() : ""
                                            textFormat: Text.PlainText
                                            color: "#64748b"
                                            font.family: alloFontFamily
                                            font.pixelSize: 10
                                            font.variableAxes: ({ "wght": 600, "opsz": 10, "ROND": 100 })
                                            elide: Text.ElideRight
                                        }
                                        Text {
                                            width: parent.width
                                            text: (modelData && modelData.length > 1) ? String(modelData[1]) : ""
                                            textFormat: Text.PlainText
                                            color: "#0f172a"
                                            font.family: alloFontFamily
                                            font.pixelSize: 14
                                            font.variableAxes: ({ "wght": 650, "opsz": 16, "ROND": 100 })
                                            elide: Text.ElideRight
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Mode B: Bounded Frame Stream viewport (validated QImage via QQuickImageProvider)
                Rectangle {
                    anchors.fill: parent
                    visible: clusterModel.widgetMode === "frame_stream"
                    radius: 20
                    color: "#0f172a"
                    border.color: "#cbd5e1"
                    border.width: 1
                    clip: true

                    Image {
                        anchors.fill: parent
                        anchors.margins: 4
                        source: clusterModel.widgetFrameSeq > 0
                            ? ("image://clusterwidget/frame/" + clusterModel.widgetFrameSeq)
                            : ""
                        fillMode: Image.PreserveAspectFit
                        cache: false
                        smooth: true
                        asynchronous: false
                    }

                    Rectangle {
                        anchors.left: parent.left
                        anchors.bottom: parent.bottom
                        anchors.margins: 12
                        width: Math.min(parent.width - 24, frameMetaText.implicitWidth + 20)
                        height: 24
                        radius: 12
                        color: "#cc0f172a"
                        border.color: "#334155"
                        border.width: 1

                        Text {
                            id: frameMetaText
                            anchors.centerIn: parent
                            text: "FRAME STREAM · " + clusterModel.widgetFrameWidth + "×" + clusterModel.widgetFrameHeight
                                + " · " + clusterModel.widgetId
                            textFormat: Text.PlainText
                            color: "#e2e8f0"
                            font.family: alloFontFamily
                            font.pixelSize: 10
                            font.variableAxes: ({ "wght": 600, "opsz": 10, "ROND": 100 })
                            elide: Text.ElideRight
                        }
                    }
                }
            }
        }
    }
}
