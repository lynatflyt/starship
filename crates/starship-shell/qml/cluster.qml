import QtQuick

Window {
    visible: true
    width: 800
    height: 420
    title: "Cluster"
    flags: Qt.Window | Qt.FramelessWindowHint
    // Right 50% remains opaque white unless a ClusterWidget is active; fades to reveal the widget underneath.
    color: "transparent"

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

        // Right 50%: reserved for ClusterWidget (opaque white when idle, transparent when widget is active)
        Item {
            id: widgetPane
            anchors.top: parent.top
            anchors.bottom: parent.bottom
            anchors.left: driverPane.right
            anchors.right: parent.right

            Rectangle {
                anchors.fill: parent
                color: "#ffffff"
                opacity: 1.0 - root.widgetOpen
            }
        }
    }
}
