import QtQuick

Rectangle {
    id: root
    width: 1280
    height: 480
    color: "#0e151d"

    property var snap: examplesModel.snapshot
    property var sb: snap.sandbox ? snap.sandbox : ({})
    property var w: snap.widget ? snap.widget : ({})
    property var v: snap.vehicle ? snap.vehicle : ({})
    property var ph: snap.phone ? snap.phone : ({})
    property var link: snap.link ? snap.link : ({})
    property var catalog: snap.catalog ? snap.catalog : ([])

    // Editable NavData controls state
    property string navTitle: "Starship Navigation"
    property string navManeuver: "Turn Right onto Market St"
    property string navSubtitle: "ClusterWidget Zero-Trust Demo"
    property int navDistanceM: 250
    property int navHeadingDeg: 90
    property string navAccent: "#38bdf8"
    property int cabinTempTenths: 215

    function toneColor(tone) {
        if (tone === "ok" || tone === "presented") return "#34d399"
        if (tone === "warn" || tone === "pending") return "#fbbf24"
        if (tone === "err" || tone === "denied") return "#f87171"
        if (tone === "info") return "#38bdf8"
        return "#94a3b8"
    }

    function sendNavNow() {
        examplesModel.dispatch({
            module: "cluster_widget",
            action: "send_nav_data",
            title: root.navTitle,
            maneuver: root.navManeuver,
            subtitle: root.navSubtitle,
            distance_m: root.navDistanceM,
            heading_deg: root.navHeadingDeg,
            accent: root.navAccent
        })
    }

    // Left API Module Sidebar
    Rectangle {
        id: sidebar
        anchors.top: parent.top
        anchors.bottom: parent.bottom
        anchors.left: parent.left
        width: Math.min(244, Math.max(185, Math.round(root.width * 0.25)))
        color: "#131c27"

        Rectangle {
            anchors.top: parent.top
            anchors.bottom: parent.bottom
            anchors.right: parent.right
            width: 1
            color: "#223142"
        }

        Column {
            id: sidebarHeader
            anchors.top: parent.top
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.margins: 14
            spacing: 8

            Column {
                width: parent.width
                spacing: 3
                Text {
                    width: parent.width
                    text: "API EXAMPLES"
                    color: "#38bdf8"
                    font.pixelSize: 12
                    font.bold: true
                    font.letterSpacing: 1.4
                }
                Text {
                    width: parent.width
                    text: "Radio Developer Suite"
                    color: "#e7edf4"
                    font.pixelSize: 17
                    font.bold: true
                    elide: Text.ElideRight
                }
                Text {
                    width: parent.width
                    text: "Infotainment Userland"
                    color: "#7f93a8"
                    font.pixelSize: 12
                    elide: Text.ElideRight
                }
            }

            Rectangle {
                width: parent.width
                height: 1
                color: "#223142"
            }
        }

        Flickable {
            anchors.top: sidebarHeader.bottom
            anchors.bottom: sidebarFooter.top
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.leftMargin: 14
            anchors.rightMargin: 14
            anchors.topMargin: 10
            anchors.bottomMargin: 10
            contentWidth: width
            contentHeight: navListCol.implicitHeight
            clip: true

            Column {
                id: navListCol
                width: parent.width
                spacing: 10

                Repeater {
                    model: root.catalog
                    delegate: Rectangle {
                        required property var modelData
                        width: parent.width
                        height: 66
                        radius: 10
                        property bool selected: examplesModel.activePage === modelData.id
                        color: selected ? "#1b2b3d" : (navMouse.containsMouse ? "#172330" : "#111821")
                        border.color: selected ? "#38bdf8" : "#223142"
                        border.width: selected ? 2 : 1

                        Row {
                            anchors.fill: parent
                            anchors.margins: 10
                            spacing: 10

                            Rectangle {
                                width: 10
                                height: 10
                                radius: 5
                                anchors.verticalCenter: parent.verticalCenter
                                color: root.toneColor(modelData.tone)
                            }

                            Column {
                                anchors.verticalCenter: parent.verticalCenter
                                width: parent.width - 24
                                spacing: 2

                                Text {
                                    width: parent.width
                                    text: modelData.title
                                    color: "#e7edf4"
                                    font.pixelSize: 14
                                    font.bold: true
                                    elide: Text.ElideRight
                                }
                                Text {
                                    width: parent.width
                                    text: modelData.api + " · " + modelData.badge
                                    color: root.toneColor(modelData.tone)
                                    font.pixelSize: 11
                                    elide: Text.ElideRight
                                }
                            }
                        }

                        MouseArea {
                            id: navMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            onClicked: examplesModel.activePage = modelData.id
                        }
                    }
                }
            }
        }

        Rectangle {
            id: sidebarFooter
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.margins: 14
            height: 58
            radius: 8
            color: "#0f1720"
            border.color: "#1e2c3b"
            border.width: 1

            Column {
                anchors.centerIn: parent
                width: parent.width - 16
                spacing: 3
                Row {
                    width: parent.width
                    spacing: 6
                    Rectangle {
                        width: 8
                        height: 8
                        radius: 4
                        anchors.verticalCenter: parent.verticalCenter
                        color: root.toneColor(link.tone)
                    }
                    Text {
                        width: parent.width - 14
                        text: link.label || "Waiting for Cluster"
                        color: root.toneColor(link.tone)
                        font.pixelSize: 11
                        font.bold: true
                        elide: Text.ElideRight
                    }
                }
                Text {
                    width: parent.width
                    text: root.catalog.length + " API modules loaded"
                    color: "#6b8096"
                    font.pixelSize: 11
                    elide: Text.ElideRight
                }
            }
        }
    }

    // Main Content Area
    Item {
        id: contentArea
        anchors.top: parent.top
        anchors.bottom: parent.bottom
        anchors.left: sidebar.right
        anchors.right: parent.right
        property bool narrowLayout: width < 760

        // Error Banner (if any)
        Rectangle {
            id: errorBanner
            visible: examplesModel.lastError.length > 0
            anchors.top: parent.top
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.margins: 12
            height: visible ? 36 : 0
            radius: 8
            color: "#3b171b"
            border.color: "#f87171"
            border.width: 1
            z: 10

            Text {
                anchors.left: parent.left
                anchors.right: dismissErr.left
                anchors.verticalCenter: parent.verticalCenter
                anchors.margins: 10
                text: examplesModel.lastError
                color: "#fecaca"
                font.pixelSize: 12
                elide: Text.ElideRight
            }
            Rectangle {
                id: dismissErr
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                anchors.rightMargin: 8
                width: 60
                height: 24
                radius: 6
                color: "#572127"
                Text {
                    anchors.centerIn: parent
                    text: "Dismiss"
                    color: "#fecaca"
                    font.pixelSize: 11
                }
                MouseArea {
                    anchors.fill: parent
                    onClicked: examplesModel.clearError()
                }
            }
        }

        // PAGE 0: APP SANDBOX & AUDIO FOCUS
        Flickable {
            visible: examplesModel.activePage === "app_sandbox"
            anchors.top: errorBanner.visible ? errorBanner.bottom : parent.top
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.margins: 14
            contentWidth: width
            contentHeight: sandboxCol.implicitHeight + 16
            clip: true

            Column {
                id: sandboxCol
                width: parent.width
                spacing: 12

                // Header Card
                Rectangle {
                    width: parent.width
                    height: 68
                    radius: 10
                    color: "#141e29"
                    border.color: "#223142"
                    border.width: 1

                    Row {
                        anchors.fill: parent
                        anchors.margins: 12
                        spacing: 12

                        Column {
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.max(120, parent.width - sbBadge.width - 12)
                            spacing: 3
                            Text {
                                width: parent.width
                                text: (sb.app_name || "API Examples") + " · Sandbox & Audio Focus (" + (sb.app_id || "org.starship.examples") + ")"
                                color: "#e7edf4"
                                font.pixelSize: 16
                                font.bold: true
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: "Mode: " + (sb.sandbox_mode || "unknown")
                                      + " · WAYLAND_SOCKET=" + ((sb.wayland_socket_fd !== undefined && sb.wayland_socket_fd !== null) ? sb.wayland_socket_fd : "env")
                                      + " · STARSHIP_BROKER_FD=" + ((sb.broker_fd !== undefined && sb.broker_fd !== null) ? sb.broker_fd : "—")
                                color: "#8ba0b5"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }
                        }

                        Rectangle {
                            id: sbBadge
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.min(236, Math.max(175, Math.round(parent.width * 0.36)))
                            height: 40
                            radius: 8
                            color: "#0f1720"
                            border.color: root.toneColor(sb.lifecycle_tone)
                            border.width: 1

                            Column {
                                anchors.centerIn: parent
                                width: parent.width - 12
                                Text {
                                    width: parent.width
                                    horizontalAlignment: Text.AlignHCenter
                                    text: sb.lifecycle || "Foreground"
                                    color: root.toneColor(sb.lifecycle_tone)
                                    font.pixelSize: 13
                                    font.bold: true
                                    elide: Text.ElideRight
                                }
                                Text {
                                    width: parent.width
                                    horizontalAlignment: Text.AlignHCenter
                                    text: sb.audio_active
                                          ? ("Audio Focus: " + (sb.audio_role || "active") + " #" + (sb.audio_lease_id || 0))
                                          : (sb.broker_active ? "Broker Active · No Audio Lease" : "Standalone Preview Mode")
                                    color: "#7f93a8"
                                    font.pixelSize: 11
                                    elide: Text.ElideRight
                                }
                            }
                        }
                    }
                }

                // Action Bar
                Flow {
                    width: parent.width
                    spacing: 8

                    Rectangle {
                        width: 164
                        height: 40
                        radius: 8
                        color: reqMediaMouse.pressed ? "#1d73a3" : "#228be6"
                        Text {
                            anchors.centerIn: parent
                            text: "Request Media Focus"
                            color: "#ffffff"
                            font.pixelSize: 13
                            font.bold: true
                        }
                        MouseArea {
                            id: reqMediaMouse
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "app_sandbox", action: "request_audio", role: "media" })
                        }
                    }

                    Rectangle {
                        width: 152
                        height: 40
                        radius: 8
                        color: "#1b2a3c"
                        border.color: "#334b66"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: "Request Nav Focus"
                            color: "#d4e2f0"
                            font.pixelSize: 13
                            font.bold: true
                        }
                        MouseArea {
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "app_sandbox", action: "request_audio", role: "navigation" })
                        }
                    }

                    Rectangle {
                        width: 124
                        height: 40
                        radius: 8
                        opacity: sb.audio_active ? 1.0 : 0.45
                        color: relAudioMouse.pressed ? "#7f1d1d" : "#991b1b"
                        Text {
                            anchors.centerIn: parent
                            text: "Release Audio"
                            color: "#fee2e2"
                            font.pixelSize: 13
                            font.bold: true
                        }
                        MouseArea {
                            id: relAudioMouse
                            enabled: !!sb.audio_active
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "app_sandbox", action: "release_audio" })
                        }
                    }

                    Rectangle {
                        width: 164
                        height: 40
                        radius: 8
                        color: sb.auto_ack_revoke ? "#103227" : "#3a2511"
                        border.color: sb.auto_ack_revoke ? "#34d399" : "#fbbf24"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: sb.auto_ack_revoke ? "Auto-Ack Revoke: ON" : "Auto-Ack Revoke: OFF"
                            color: sb.auto_ack_revoke ? "#6ee7b7" : "#fde68a"
                            font.pixelSize: 12
                            font.bold: true
                        }
                        MouseArea {
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({
                                module: "app_sandbox",
                                action: "set_auto_ack_revoke",
                                enabled: !sb.auto_ack_revoke
                            })
                        }
                    }

                    Rectangle {
                        width: 190
                        height: 40
                        radius: 8
                        color: "#2b1b24"
                        border.color: "#f87171"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: "Probe Undeclared Widevine"
                            color: "#fecaca"
                            font.pixelSize: 12
                            font.bold: true
                        }
                        MouseArea {
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "app_sandbox", action: "probe_widevine" })
                        }
                    }

                    Rectangle {
                        width: 108
                        height: 40
                        radius: 8
                        color: "#1b2a3c"
                        border.color: "#334b66"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: "Ping Broker"
                            color: "#d4e2f0"
                            font.pixelSize: 12
                            font.bold: true
                        }
                        MouseArea {
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "app_sandbox", action: "ping_broker" })
                        }
                    }
                }

                // Audio Lease & Undeclared Probe Diagnostics Strip
                Rectangle {
                    width: parent.width
                    implicitHeight: diagStripCol.implicitHeight + 16
                    radius: 8
                    color: "#111a24"
                    border.color: "#223142"
                    border.width: 1

                    Column {
                        id: diagStripCol
                        anchors.left: parent.left
                        anchors.right: parent.right
                        anchors.top: parent.top
                        anchors.margins: 8
                        spacing: 4

                        Row {
                            width: parent.width
                            spacing: 16
                            Text {
                                text: "Audio Lease: " + (sb.audio_active ? (sb.audio_role + " (#" + sb.audio_lease_id + ")") : "None")
                                color: root.toneColor(sb.audio_tone)
                                font.pixelSize: 12
                                font.bold: true
                            }
                            Text {
                                width: Math.max(120, parent.width - 210)
                                text: "Checkpoint: " + (sb.checkpoint_status || "No active checkpoint flush yet")
                                color: "#a8b7c6"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }
                        }

                        Text {
                            width: parent.width
                            text: "Widevine Probe: " + (sb.last_probe_result || "—")
                            color: root.toneColor(sb.last_probe_tone)
                            font.pixelSize: 12
                            wrapMode: Text.Wrap
                        }
                    }
                }

                // Two-column Manifest Capabilities + Live Broker Event Log
                Flow {
                    width: parent.width
                    spacing: 12

                    // Declared Manifest Capabilities & Mandatory Reasons
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.54
                        height: 272
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            anchors.fill: parent
                            anchors.margins: 12
                            spacing: 8

                            Row {
                                width: parent.width
                                Text {
                                    text: "Declared Manifest Capabilities & Reasons"
                                    color: "#e7edf4"
                                    font.pixelSize: 14
                                    font.bold: true
                                    width: parent.width - 110
                                    elide: Text.ElideRight
                                }
                                Text {
                                    width: 110
                                    horizontalAlignment: Text.AlignRight
                                    text: (sb.capabilities ? sb.capabilities.length : 0) + " declared"
                                    color: "#7f93a8"
                                    font.pixelSize: 12
                                }
                            }

                            Rectangle {
                                width: parent.width
                                height: 222
                                radius: 8
                                color: "#0c1219"
                                border.color: "#1e2c3b"
                                border.width: 1

                                Flickable {
                                    anchors.fill: parent
                                    anchors.margins: 8
                                    contentWidth: width
                                    contentHeight: capsCol.implicitHeight
                                    clip: true

                                    Column {
                                        id: capsCol
                                        width: parent.width
                                        spacing: 6

                                        Repeater {
                                            model: sb.capabilities ? sb.capabilities : ([])
                                            delegate: Rectangle {
                                                required property var modelData
                                                width: parent.width
                                                implicitHeight: capRowCol.implicitHeight + 12
                                                radius: 6
                                                color: "#121b26"
                                                border.color: "#1f2e3f"
                                                border.width: 1

                                                Column {
                                                    id: capRowCol
                                                    anchors.left: parent.left
                                                    anchors.right: parent.right
                                                    anchors.top: parent.top
                                                    anchors.margins: 6
                                                    spacing: 3

                                                    Row {
                                                        width: parent.width
                                                        spacing: 8
                                                        Text {
                                                            width: parent.width - 78
                                                            text: modelData.id
                                                            color: "#e7edf4"
                                                            font.pixelSize: 12
                                                            font.bold: true
                                                            elide: Text.ElideRight
                                                        }
                                                        Rectangle {
                                                            width: 70
                                                            height: 18
                                                            radius: 4
                                                            color: "#0f1720"
                                                            border.color: modelData.granted ? "#34d399" : "#fbbf24"
                                                            border.width: 1
                                                            Text {
                                                                anchors.centerIn: parent
                                                                text: modelData.granted ? "GRANTED" : "DECLARED"
                                                                color: modelData.granted ? "#34d399" : "#fbbf24"
                                                                font.pixelSize: 9
                                                                font.bold: true
                                                            }
                                                        }
                                                    }

                                                    Text {
                                                        width: parent.width
                                                        text: modelData.reason
                                                        color: "#9fb3c8"
                                                        font.pixelSize: 11
                                                        wrapMode: Text.Wrap
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Live AppBroker Event Log
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.46
                        height: 272
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            anchors.fill: parent
                            anchors.margins: 12
                            spacing: 8

                            Row {
                                width: parent.width
                                Text {
                                    text: "Live AppBroker Events"
                                    color: "#e7edf4"
                                    font.pixelSize: 14
                                    font.bold: true
                                    width: parent.width - 76
                                    elide: Text.ElideRight
                                }
                                Rectangle {
                                    width: 72
                                    height: 24
                                    radius: 6
                                    color: "#192432"
                                    border.color: "#2b3d52"
                                    border.width: 1
                                    Text {
                                        anchors.centerIn: parent
                                        text: "Clear"
                                        color: "#b7c7d8"
                                        font.pixelSize: 11
                                    }
                                    MouseArea {
                                        anchors.fill: parent
                                        onClicked: examplesModel.dispatch({ module: "app_sandbox", action: "clear_log" })
                                    }
                                }
                            }

                            Rectangle {
                                width: parent.width
                                height: 222
                                radius: 8
                                color: "#0c1219"
                                border.color: "#1e2c3b"
                                border.width: 1

                                Flickable {
                                    anchors.fill: parent
                                    anchors.margins: 8
                                    contentWidth: width
                                    contentHeight: sbLogCol.implicitHeight
                                    clip: true

                                    Column {
                                        id: sbLogCol
                                        width: parent.width
                                        spacing: 4
                                        Repeater {
                                            model: sb.events ? sb.events : ([])
                                            delegate: Text {
                                                required property string modelData
                                                width: parent.width
                                                text: modelData
                                                color: "#a8b7c6"
                                                font.pixelSize: 11
                                                wrapMode: Text.Wrap
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // PAGE 1: CLUSTER WIDGET API
        Flickable {
            visible: examplesModel.activePage === "cluster_widget"
            anchors.top: errorBanner.visible ? errorBanner.bottom : parent.top
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.margins: 14
            contentWidth: width
            contentHeight: widgetCol.implicitHeight + 16
            clip: true

            Column {
                id: widgetCol
                width: parent.width
                spacing: 12

                // Header Card
                Rectangle {
                    width: parent.width
                    height: 68
                    radius: 10
                    color: "#141e29"
                    border.color: "#223142"
                    border.width: 1

                    Row {
                        anchors.fill: parent
                        anchors.margins: 12
                        spacing: 12

                        Column {
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.max(120, parent.width - wBadge.width - 12)
                            spacing: 3
                            Text {
                                width: parent.width
                                text: "Cluster Widget API (widget_ipc)"
                                color: "#e7edf4"
                                font.pixelSize: 16
                                font.bold: true
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: "Bundle: " + (w.bundle_status || "unknown") + " · SHA-256: " + (w.bundle_sha_short || "—") + " · Host: " + (w.host_socket || "—")
                                color: "#8ba0b5"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }
                        }

                        Rectangle {
                            id: wBadge
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.min(226, Math.max(165, Math.round(parent.width * 0.36)))
                            height: 40
                            radius: 8
                            color: "#0f1720"
                            border.color: root.toneColor(w.phase_tone)
                            border.width: 1

                            Column {
                                anchors.centerIn: parent
                                width: parent.width - 12
                                Text {
                                    width: parent.width
                                    horizontalAlignment: Text.AlignHCenter
                                    text: w.phase || "Idle"
                                    color: root.toneColor(w.phase_tone)
                                    font.pixelSize: 13
                                    font.bold: true
                                    elide: Text.ElideRight
                                }
                                Text {
                                    width: parent.width
                                    horizontalAlignment: Text.AlignHCenter
                                    text: w.session_id ? ("Session #" + w.session_id + (w.upload_needed ? " · Uploaded" : " · Cache Hit")) : "No active dash session"
                                    color: "#7f93a8"
                                    font.pixelSize: 11
                                    elide: Text.ElideRight
                                }
                            }
                        }
                    }
                }

                // Primary Action Buttons
                Flow {
                    width: parent.width
                    spacing: 8

                    Rectangle {
                        width: 170
                        height: 40
                        radius: 8
                        color: spawnMouse.pressed ? "#1d73a3" : "#228be6"
                        Text {
                            anchors.centerIn: parent
                            text: w.active ? "Respawn on Dash" : "Spawn Widget on Dash"
                            color: "#ffffff"
                            font.pixelSize: 13
                            font.bold: true
                        }
                        MouseArea {
                            id: spawnMouse
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "cluster_widget", action: "spawn" })
                        }
                    }

                    Rectangle {
                        width: 120
                        height: 40
                        radius: 8
                        opacity: w.active ? 1.0 : 0.45
                        color: closeMouse.pressed ? "#7f1d1d" : "#991b1b"
                        Text {
                            anchors.centerIn: parent
                            text: "Close Widget"
                            color: "#fee2e2"
                            font.pixelSize: 13
                            font.bold: true
                        }
                        MouseArea {
                            id: closeMouse
                            enabled: !!w.active
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "cluster_widget", action: "close" })
                        }
                    }

                    Rectangle {
                        width: 136
                        height: 40
                        radius: 8
                        opacity: w.active ? 1.0 : 0.45
                        color: "#1b2a3c"
                        border.color: "#334b66"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: "Send Heartbeat"
                            color: "#d4e2f0"
                            font.pixelSize: 12
                            font.bold: true
                        }
                        MouseArea {
                            enabled: !!w.active
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "cluster_widget", action: "heartbeat" })
                        }
                    }

                    Rectangle {
                        width: 146
                        height: 40
                        radius: 8
                        color: w.heartbeat_enabled ? "#103227" : "#3a2511"
                        border.color: w.heartbeat_enabled ? "#34d399" : "#fbbf24"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: w.heartbeat_enabled ? "Auto-HB: ON" : "Auto-HB: PAUSED"
                            color: w.heartbeat_enabled ? "#6ee7b7" : "#fde68a"
                            font.pixelSize: 12
                            font.bold: true
                        }
                        MouseArea {
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({
                                module: "cluster_widget",
                                action: "set_heartbeat_enabled",
                                enabled: !w.heartbeat_enabled
                            })
                        }
                    }

                    Rectangle {
                        width: 150
                        height: 40
                        radius: 8
                        opacity: w.active ? 1.0 : 0.45
                        color: "#1b2a3c"
                        border.color: "#334b66"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: "Send Asset Chunk"
                            color: "#d4e2f0"
                            font.pixelSize: 12
                            font.bold: true
                        }
                        MouseArea {
                            enabled: !!w.active
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({
                                module: "cluster_widget",
                                action: "send_asset",
                                name: "route_tiles_v1.bin"
                            })
                        }
                    }
                }

                // Two-column Interactive Controls + Wire Log (stacks on narrow widths)
                Flow {
                    width: parent.width
                    spacing: 12

                    // NavData Live Streamer Card
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.52
                        height: 292
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            anchors.fill: parent
                            anchors.margins: 12
                            spacing: 9

                            Row {
                                width: parent.width
                                spacing: 8
                                Text {
                                    text: "DataChannel::NavData (Latest-Wins)"
                                    color: "#e7edf4"
                                    font.pixelSize: 14
                                    font.bold: true
                                    width: parent.width - 146
                                    elide: Text.ElideRight
                                }
                                Rectangle {
                                    width: 138
                                    height: 26
                                    radius: 6
                                    color: w.auto_stream ? "#0f3246" : "#182330"
                                    border.color: w.auto_stream ? "#38bdf8" : "#2f4358"
                                    border.width: 1
                                    Text {
                                        anchors.centerIn: parent
                                        text: w.auto_stream ? "Auto-Stream: ON" : "Auto-Stream: OFF"
                                        color: w.auto_stream ? "#7dd3fc" : "#9fb3c8"
                                        font.pixelSize: 11
                                        font.bold: true
                                    }
                                    MouseArea {
                                        anchors.fill: parent
                                        onClicked: examplesModel.dispatch({
                                            module: "cluster_widget",
                                            action: "set_auto_stream",
                                            enabled: !w.auto_stream
                                        })
                                    }
                                }
                            }

                            Text {
                                text: "Maneuver Presets"
                                color: "#8ba0b5"
                                font.pixelSize: 11
                            }

                            Row {
                                width: parent.width
                                spacing: 6
                                Repeater {
                                    model: [
                                        { label: "Turn Right", maneuver: "Turn Right onto Market St", deg: 90, dist: 250 },
                                        { label: "Merge Left", maneuver: "Keep Left onto I-280 N", deg: 315, dist: 450 },
                                        { label: "Straight", maneuver: "Continue on Skyline Blvd", deg: 0, dist: 900 },
                                        { label: "Arrived", maneuver: "Destination on Right", deg: 45, dist: 20 }
                                    ]
                                    delegate: Rectangle {
                                        required property var modelData
                                        width: (parent.width - 18) / 4
                                        height: 30
                                        radius: 6
                                        color: root.navManeuver === modelData.maneuver ? "#1d354d" : "#192432"
                                        border.color: root.navManeuver === modelData.maneuver ? "#38bdf8" : "#2b3d52"
                                        border.width: 1
                                        Text {
                                            anchors.centerIn: parent
                                            text: modelData.label
                                            color: "#dce6f0"
                                            font.pixelSize: 11
                                        }
                                        MouseArea {
                                            anchors.fill: parent
                                            onClicked: {
                                                root.navManeuver = modelData.maneuver
                                                root.navHeadingDeg = modelData.deg
                                                root.navDistanceM = modelData.dist
                                                if (w.active) root.sendNavNow()
                                            }
                                        }
                                    }
                                }
                            }

                            Row {
                                width: parent.width
                                spacing: 10
                                Column {
                                    width: Math.max(244, (parent.width - 10) * 0.60)
                                    spacing: 4
                                    Text {
                                        width: parent.width
                                        text: "Heading: " + root.navHeadingDeg + "° · Distance: " + root.navDistanceM + " m"
                                        color: "#8ba0b5"
                                        font.pixelSize: 11
                                        elide: Text.ElideRight
                                    }
                                    Row {
                                        spacing: 6
                                        Repeater {
                                            model: [
                                                { label: "-50m", delta: -50 },
                                                { label: "+50m", delta: 50 },
                                                { label: "⟲ 45°", rot: -45 },
                                                { label: "⟳ 45°", rot: 45 }
                                            ]
                                            delegate: Rectangle {
                                                required property var modelData
                                                width: 56
                                                height: 30
                                                radius: 6
                                                color: "#192432"
                                                border.color: "#2b3d52"
                                                border.width: 1
                                                Text {
                                                    anchors.centerIn: parent
                                                    text: modelData.label
                                                    color: "#dce6f0"
                                                    font.pixelSize: 11
                                                }
                                                MouseArea {
                                                    anchors.fill: parent
                                                    onClicked: {
                                                        if (modelData.delta !== undefined) {
                                                            root.navDistanceM = Math.max(0, root.navDistanceM + modelData.delta)
                                                        }
                                                        if (modelData.rot !== undefined) {
                                                            root.navHeadingDeg = (root.navHeadingDeg + modelData.rot + 360) % 360
                                                        }
                                                        if (w.active) root.sendNavNow()
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                Column {
                                    width: Math.max(140, parent.width - 254)
                                    spacing: 4
                                    Text {
                                        text: "Dash Accent"
                                        color: "#8ba0b5"
                                        font.pixelSize: 11
                                    }
                                    Row {
                                        spacing: 6
                                        Repeater {
                                            model: ["#38bdf8", "#34d399", "#fbbf24", "#f472b6"]
                                            delegate: Rectangle {
                                                required property string modelData
                                                width: 28
                                                height: 28
                                                radius: 14
                                                color: modelData
                                                border.color: root.navAccent === modelData ? "#ffffff" : "#0e151d"
                                                border.width: root.navAccent === modelData ? 3 : 1
                                                MouseArea {
                                                    anchors.fill: parent
                                                    onClicked: {
                                                        root.navAccent = modelData
                                                        if (w.active) root.sendNavNow()
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            Rectangle {
                                width: parent.width
                                height: 34
                                radius: 6
                                color: "#0f1720"
                                border.color: "#223142"
                                border.width: 1
                                Text {
                                    anchors.fill: parent
                                    anchors.margins: 8
                                    verticalAlignment: Text.AlignVCenter
                                    text: "Payload: \"" + root.navManeuver + "\" (" + root.navDistanceM + " m)"
                                    color: "#b7c7d8"
                                    font.pixelSize: 12
                                    elide: Text.ElideRight
                                }
                            }

                            Row {
                                width: parent.width
                                spacing: 10
                                Rectangle {
                                    width: 136
                                    height: 34
                                    radius: 8
                                    opacity: w.active ? 1.0 : 0.45
                                    color: "#1b3a54"
                                    border.color: "#38bdf8"
                                    border.width: 1
                                    Text {
                                        anchors.centerIn: parent
                                        text: "Send NavData"
                                        color: "#e0f2fe"
                                        font.pixelSize: 12
                                        font.bold: true
                                    }
                                    MouseArea {
                                        enabled: !!w.active
                                        anchors.fill: parent
                                        onClicked: root.sendNavNow()
                                    }
                                }
                                Text {
                                    width: parent.width - 146
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: "Sent: " + (w.nav_sent || 0) + " nav · " + (w.asset_sent || 0) + " assets · HB #" + (w.heartbeat_seq || 0)
                                    color: "#8ba0b5"
                                    font.pixelSize: 12
                                    elide: Text.ElideRight
                                }
                            }
                        }
                    }

                    // Diagnostics & Wire Log Card
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.48
                        height: 292
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            anchors.fill: parent
                            anchors.margins: 12
                            spacing: 8

                            Row {
                                width: parent.width
                                Text {
                                    text: "Lifecycle & Tunnel Events"
                                    color: "#e7edf4"
                                    font.pixelSize: 14
                                    font.bold: true
                                    width: parent.width - 76
                                    elide: Text.ElideRight
                                }
                                Rectangle {
                                    width: 72
                                    height: 24
                                    radius: 6
                                    color: "#192432"
                                    border.color: "#2b3d52"
                                    border.width: 1
                                    Text {
                                        anchors.centerIn: parent
                                        text: "Clear"
                                        color: "#b7c7d8"
                                        font.pixelSize: 11
                                    }
                                    MouseArea {
                                        anchors.fill: parent
                                        onClicked: examplesModel.dispatch({ module: "cluster_widget", action: "clear_log" })
                                    }
                                }
                            }

                            Flow {
                                width: parent.width
                                spacing: 12
                                Text {
                                    text: "Guest Loaded: " + (w.guest_loaded ? ("Yes (ABI " + w.guest_abi + ")") : "No")
                                    color: w.guest_loaded ? "#34d399" : "#7f93a8"
                                    font.pixelSize: 12
                                }
                                Text {
                                    text: "Guest Ready: " + (w.guest_ready ? "Yes" : "No")
                                    color: w.guest_ready ? "#34d399" : "#7f93a8"
                                    font.pixelSize: 12
                                }
                                Text {
                                    text: "Presented: " + (w.presented ? "Yes" : "No")
                                    color: w.presented ? "#34d399" : "#7f93a8"
                                    font.pixelSize: 12
                                }
                            }

                            Rectangle {
                                width: parent.width
                                height: 204
                                radius: 8
                                color: "#0c1219"
                                border.color: "#1e2c3b"
                                border.width: 1

                                Flickable {
                                    anchors.fill: parent
                                    anchors.margins: 8
                                    contentWidth: width
                                    contentHeight: logCol.implicitHeight
                                    clip: true

                                    Column {
                                        id: logCol
                                        width: parent.width
                                        spacing: 4
                                        Repeater {
                                            model: w.events ? w.events : ([])
                                            delegate: Text {
                                                required property string modelData
                                                width: parent.width
                                                text: modelData
                                                color: "#a8b7c6"
                                                font.pixelSize: 11
                                                wrapMode: Text.Wrap
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // PAGE 2: VEHICLE DATA API
        Flickable {
            visible: examplesModel.activePage === "vehicle_data"
            anchors.top: errorBanner.visible ? errorBanner.bottom : parent.top
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.margins: 14
            contentWidth: width
            contentHeight: vehicleCol.implicitHeight + 16
            clip: true

            Column {
                id: vehicleCol
                width: parent.width
                spacing: 12

                // Header Card
                Rectangle {
                    width: parent.width
                    height: 68
                    radius: 10
                    color: "#141e29"
                    border.color: "#223142"
                    border.width: 1

                    Row {
                        anchors.fill: parent
                        anchors.margins: 12
                        spacing: 12

                        Column {
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.max(120, parent.width - vBadge.width - 12)
                            spacing: 3
                            Text {
                                width: parent.width
                                text: "Vehicle Data API (vehicle_ipc)"
                                color: "#e7edf4"
                                font.pixelSize: 16
                                font.bold: true
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: "Socket: " + (v.socket_path || "unavailable") + " · " + (v.adapter_summary || "No adapter details")
                                color: "#8ba0b5"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }
                        }

                        Rectangle {
                            id: vBadge
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.min(226, Math.max(165, Math.round(parent.width * 0.36)))
                            height: 40
                            radius: 8
                            color: "#0f1720"
                            border.color: root.toneColor(v.status_tone)
                            border.width: 1

                            Column {
                                anchors.centerIn: parent
                                width: parent.width - 12
                                Text {
                                    width: parent.width
                                    horizontalAlignment: Text.AlignHCenter
                                    text: v.status_label || "Idle"
                                    color: root.toneColor(v.status_tone)
                                    font.pixelSize: 13
                                    font.bold: true
                                    elide: Text.ElideRight
                                }
                                Text {
                                    width: parent.width
                                    horizontalAlignment: Text.AlignHCenter
                                    text: v.subscribing ? ("Live Stream · HB #" + (v.heartbeats || 0)) : ("Last query: " + (v.last_latency || "—"))
                                    color: "#7f93a8"
                                    font.pixelSize: 11
                                    elide: Text.ElideRight
                                }
                            }
                        }
                    }
                }

                // Action Bar
                Flow {
                    width: parent.width
                    spacing: 8

                    Rectangle {
                        width: 196
                        height: 40
                        radius: 8
                        color: getMouse.pressed ? "#1d73a3" : "#228be6"
                        Text {
                            anchors.centerIn: parent
                            text: "Request State (GetState)"
                            color: "#ffffff"
                            font.pixelSize: 13
                            font.bold: true
                        }
                        MouseArea {
                            id: getMouse
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "vehicle_data", action: "get_state" })
                        }
                    }

                    Rectangle {
                        width: 164
                        height: 40
                        radius: 8
                        color: v.subscribing ? "#103227" : "#1b2a3c"
                        border.color: v.subscribing ? "#34d399" : "#334b66"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: v.subscribing ? "Subscribe: ACTIVE" : "Start Subscribe"
                            color: v.subscribing ? "#6ee7b7" : "#d4e2f0"
                            font.pixelSize: 13
                            font.bold: true
                        }
                        MouseArea {
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({ module: "vehicle_data", action: "toggle_subscribe" })
                        }
                    }

                    // Command Temp Stepper + Button
                    Rectangle {
                        width: 110
                        height: 40
                        radius: 8
                        color: "#141e29"
                        border.color: "#2b3d52"
                        border.width: 1

                        Row {
                            anchors.fill: parent
                            Rectangle {
                                width: 32
                                height: 40
                                color: "transparent"
                                Text {
                                    anchors.centerIn: parent
                                    text: "−"
                                    color: "#dce6f0"
                                    font.pixelSize: 18
                                }
                                MouseArea {
                                    anchors.fill: parent
                                    onClicked: root.cabinTempTenths = Math.max(150, root.cabinTempTenths - 5)
                                }
                            }
                            Text {
                                width: 46
                                height: 40
                                verticalAlignment: Text.AlignVCenter
                                horizontalAlignment: Text.AlignHCenter
                                text: (root.cabinTempTenths / 10).toFixed(1) + "°C"
                                color: "#e7edf4"
                                font.pixelSize: 12
                                font.bold: true
                            }
                            Rectangle {
                                width: 32
                                height: 40
                                color: "transparent"
                                Text {
                                    anchors.centerIn: parent
                                    text: "+"
                                    color: "#dce6f0"
                                    font.pixelSize: 18
                                }
                                MouseArea {
                                    anchors.fill: parent
                                    onClicked: root.cabinTempTenths = Math.min(300, root.cabinTempTenths + 5)
                                }
                            }
                        }
                    }

                    Rectangle {
                        width: 210
                        height: 40
                        radius: 8
                        color: "#1b2a3c"
                        border.color: "#334b66"
                        border.width: 1
                        Text {
                            anchors.centerIn: parent
                            text: "Command: SetCabinTemp"
                            color: "#d4e2f0"
                            font.pixelSize: 12
                            font.bold: true
                        }
                        MouseArea {
                            anchors.fill: parent
                            onClicked: examplesModel.dispatch({
                                module: "vehicle_data",
                                action: "send_command",
                                tenths_celsius: root.cabinTempTenths
                            })
                        }
                    }
                }

                // Two-column Signals + Raw JSON / Command Result (stacks on narrow widths)
                Flow {
                    width: parent.width
                    spacing: 12

                    // Canonical Signals Card
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.54
                        height: 292
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            anchors.fill: parent
                            anchors.margins: 12
                            spacing: 8

                            Row {
                                width: parent.width
                                spacing: 10
                                Text {
                                    text: "Policy-Projected Vehicle Signals"
                                    color: "#e7edf4"
                                    font.pixelSize: 14
                                    font.bold: true
                                    width: parent.width - clusterStatusText.width - 10
                                    elide: Text.ElideRight
                                }
                                Text {
                                    id: clusterStatusText
                                    text: "Cluster: " + (v.cluster_connected ? "Up" : "Down") + " · Source: " + (v.source_ready ? "Ready" : "Off")
                                    color: v.source_ready ? "#34d399" : "#fbbf24"
                                    font.pixelSize: 12
                                    horizontalAlignment: Text.AlignRight
                                    width: Math.min(200, implicitWidth)
                                }
                            }

                            Repeater {
                                model: v.signals ? v.signals : ([])
                                delegate: Rectangle {
                                    required property var modelData
                                    width: parent.width
                                    height: 52
                                    radius: 8
                                    color: "#0f1720"
                                    border.color: "#1e2c3b"
                                    border.width: 1

                                    Row {
                                        anchors.fill: parent
                                        anchors.margins: 10
                                        spacing: 8

                                        Column {
                                            anchors.verticalCenter: parent.verticalCenter
                                            width: parent.width * 0.43
                                            spacing: 2
                                            Text {
                                                width: parent.width
                                                text: modelData.label
                                                color: "#e7edf4"
                                                font.pixelSize: 13
                                                font.bold: true
                                                elide: Text.ElideRight
                                            }
                                            Text {
                                                width: parent.width
                                                text: modelData.name
                                                color: "#6b8096"
                                                font.pixelSize: 11
                                                elide: Text.ElideRight
                                            }
                                        }

                                        Text {
                                            anchors.verticalCenter: parent.verticalCenter
                                            width: parent.width * 0.30
                                            text: modelData.value
                                            color: "#ffffff"
                                            font.pixelSize: 14
                                            font.bold: true
                                            horizontalAlignment: Text.AlignRight
                                            elide: Text.ElideRight
                                        }

                                        Rectangle {
                                            anchors.verticalCenter: parent.verticalCenter
                                            width: Math.max(76, parent.width * 0.22)
                                            height: 24
                                            radius: 6
                                            color: "#15212e"
                                            border.color: root.toneColor(modelData.tone)
                                            border.width: 1
                                            Text {
                                                anchors.centerIn: parent
                                                text: modelData.state
                                                color: root.toneColor(modelData.tone)
                                                font.pixelSize: 10
                                                font.bold: true
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Raw Response & Command Diagnostics Card
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.46
                        height: 292
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            anchors.fill: parent
                            anchors.margins: 12
                            spacing: 8

                            Text {
                                width: parent.width
                                text: "Response & Policy Diagnostics"
                                color: "#e7edf4"
                                font.pixelSize: 14
                                font.bold: true
                            }

                            Text {
                                width: parent.width
                                text: "Last Command: " + (v.last_command || "None sent")
                                color: "#a8b7c6"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }

                            Rectangle {
                                width: parent.width
                                height: 212
                                radius: 8
                                color: "#0c1219"
                                border.color: "#1e2c3b"
                                border.width: 1

                                Flickable {
                                    anchors.fill: parent
                                    anchors.margins: 8
                                    contentWidth: width
                                    contentHeight: rawRespText.implicitHeight
                                    clip: true

                                    Text {
                                        id: rawRespText
                                        width: parent.width
                                        text: v.raw_json || "Click 'Request State (GetState)' to query vehicle.sock on demand."
                                        color: "#a8b7c6"
                                        font.pixelSize: 11
                                        wrapMode: Text.Wrap
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // PAGE 3: PHONE & LOCATION API
        Flickable {
            visible: examplesModel.activePage === "phone_connectivity"
            anchors.top: errorBanner.visible ? errorBanner.bottom : parent.top
            anchors.bottom: parent.bottom
            anchors.left: parent.left
            anchors.right: parent.right
            anchors.margins: 14
            contentWidth: width
            contentHeight: phoneCol.implicitHeight + 16
            clip: true

            Column {
                id: phoneCol
                width: parent.width
                spacing: 12

                // Header Card
                Rectangle {
                    width: parent.width
                    height: 68
                    radius: 10
                    color: "#141e29"
                    border.color: "#223142"
                    border.width: 1

                    Row {
                        anchors.fill: parent
                        anchors.margins: 12
                        spacing: 12

                        Column {
                            anchors.verticalCenter: parent.verticalCenter
                            width: Math.max(120, parent.width - phBadge.width - 12)
                            spacing: 3
                            Text {
                                width: parent.width
                                text: "Phone, Companion & Location API (phone_ipc + location_ipc)"
                                color: "#e7edf4"
                                font.pixelSize: 16
                                font.bold: true
                                elide: Text.ElideRight
                            }
                            Text {
                                width: parent.width
                                text: "Battery: " + (ph.battery_label || "—") + " · Clock (CTS): " + (ph.current_time_label || "—") + " · " + (ph.last_action || "Ready")
                                color: "#7f93a8"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }
                        }

                        Rectangle {
                            id: phBadge
                            anchors.verticalCenter: parent.verticalCenter
                            height: 30
                            width: Math.min(220, phBadgeText.implicitWidth + 24)
                            radius: 8
                            color: "#15212e"
                            border.color: root.toneColor(ph.status_tone || "muted")
                            border.width: 1

                            Text {
                                id: phBadgeText
                                anchors.centerIn: parent
                                width: parent.width - 14
                                horizontalAlignment: Text.AlignHCenter
                                text: ph.status_label || "Waiting"
                                color: root.toneColor(ph.status_tone || "muted")
                                font.pixelSize: 12
                                font.bold: true
                                elide: Text.ElideRight
                            }
                        }
                    }
                }

                // Transport Pills & Companion Actions
                Rectangle {
                    width: parent.width
                    implicitHeight: transportWrap.implicitHeight + 24
                    radius: 10
                    color: "#141e29"
                    border.color: "#223142"
                    border.width: 1

                    Column {
                        id: transportWrap
                        anchors.left: parent.left
                        anchors.right: parent.right
                        anchors.top: parent.top
                        anchors.margins: 12
                        spacing: 10

                        Flow {
                            width: parent.width
                            spacing: 8

                            Repeater {
                                model: [
                                    { label: "USB Tether", ok: !!ph.usb_tether },
                                    { label: "USB Companion", ok: !!ph.usb_companion },
                                    { label: "BLE ANCS/BAS", ok: !!ph.ble_connected },
                                    { label: "A2DP Audio", ok: !!ph.a2dp_connected },
                                    { label: "Internet WAN", ok: !!ph.internet_online }
                                ]
                                delegate: Rectangle {
                                    required property var modelData
                                    height: 26
                                    width: pillTxt.implicitWidth + 20
                                    radius: 6
                                    color: modelData.ok ? "#122922" : "#1c1f26"
                                    border.color: modelData.ok ? "#34d399" : "#3a4a5c"
                                    border.width: 1
                                    Text {
                                        id: pillTxt
                                        anchors.centerIn: parent
                                        text: (modelData.ok ? "● " : "○ ") + modelData.label
                                        color: modelData.ok ? "#34d399" : "#7f93a8"
                                        font.pixelSize: 11
                                        font.bold: true
                                    }
                                }
                            }
                        }

                        Flow {
                            width: parent.width
                            spacing: 8

                            Rectangle {
                                height: 32
                                width: 180
                                radius: 8
                                color: authReqMouse.containsMouse ? "#2e2742" : "#221d33"
                                border.color: "#a78bfa"
                                border.width: 1
                                Text {
                                    anchors.centerIn: parent
                                    text: "Sign In via iPhone Auth"
                                    color: "#ede9fe"
                                    font.pixelSize: 12
                                    font.bold: true
                                }
                                MouseArea {
                                    id: authReqMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: examplesModel.dispatch({ module: "phone_connectivity", action: "request_music_auth", provider: "apple_music" })
                                }
                            }

                            Rectangle {
                                height: 32
                                width: 108
                                radius: 8
                                color: refreshPhMouse.containsMouse ? "#1e3a52" : "#172b3d"
                                border.color: "#38bdf8"
                                border.width: 1
                                Text {
                                    anchors.centerIn: parent
                                    text: "Refresh"
                                    color: "#e7edf4"
                                    font.pixelSize: 12
                                    font.bold: true
                                }
                                MouseArea {
                                    id: refreshPhMouse
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: examplesModel.dispatch({ module: "phone_connectivity", action: "refresh" })
                                }
                            }

                            Text {
                                height: 32
                                verticalAlignment: Text.AlignVCenter
                                text: "Drive simulated phone/GNSS events externally via `iphone-sim` CLI"
                                color: "#7f93a8"
                                font.pixelSize: 11
                            }
                        }
                    }
                }

                // Middle Row: AVRCP Media + Companion Handoff Status
                Flow {
                    width: parent.width
                    spacing: 12

                    // AVRCP Bluetooth Media Card
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.48
                        implicitHeight: mediaCardCol.implicitHeight + 24
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            id: mediaCardCol
                            anchors.left: parent.left
                            anchors.right: parent.right
                            anchors.top: parent.top
                            anchors.margins: 12
                            spacing: 8

                            Row {
                                width: parent.width
                                Text {
                                    width: parent.width - 76
                                    text: "Bluetooth Playback (A2DP / AVRCP)"
                                    color: "#e7edf4"
                                    font.pixelSize: 14
                                    font.bold: true
                                    elide: Text.ElideRight
                                }
                                Text {
                                    width: 76
                                    horizontalAlignment: Text.AlignRight
                                    text: ph.media_status || "Stopped"
                                    color: ph.media_status === "Playing" ? "#34d399" : "#fbbf24"
                                    font.pixelSize: 12
                                    font.bold: true
                                }
                            }

                            Text {
                                width: parent.width
                                text: ph.media_title || "No active playback"
                                color: "#ffffff"
                                font.pixelSize: 16
                                font.bold: true
                                elide: Text.ElideRight
                            }

                            Text {
                                width: parent.width
                                text: (ph.media_artist || "—") + " · " + (ph.media_album || "—")
                                color: "#94a3b8"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }

                            Text {
                                width: parent.width
                                text: "Position: " + (ph.media_progress_label || "0:00 / 0:00")
                                color: "#38bdf8"
                                font.pixelSize: 12
                            }

                            Row {
                                spacing: 8
                                Repeater {
                                    model: [
                                        { label: "Prev", cmd: "previous" },
                                        { label: ph.media_status === "Playing" ? "Pause" : "Play", cmd: "toggle" },
                                        { label: "Next", cmd: "next" }
                                    ]
                                    delegate: Rectangle {
                                        required property var modelData
                                        height: 30
                                        width: 76
                                        radius: 7
                                        color: "#1a2837"
                                        border.color: "#2c4157"
                                        border.width: 1
                                        Text {
                                            anchors.centerIn: parent
                                            text: modelData.label
                                            color: "#e7edf4"
                                            font.pixelSize: 12
                                            font.bold: true
                                        }
                                        MouseArea {
                                            anchors.fill: parent
                                            cursorShape: Qt.PointingHandCursor
                                            onClicked: examplesModel.dispatch({
                                                module: "phone_connectivity",
                                                action: "media_control",
                                                command: modelData.cmd
                                            })
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Companion Handoffs Card (Maps + Auth)
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.52
                        implicitHeight: companionCardCol.implicitHeight + 24
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            id: companionCardCol
                            anchors.left: parent.left
                            anchors.right: parent.right
                            anchors.top: parent.top
                            anchors.margins: 12
                            spacing: 8

                            Text {
                                width: parent.width
                                text: "iOS Companion Handoffs (First-Party USB)"
                                color: "#e7edf4"
                                font.pixelSize: 14
                                font.bold: true
                                elide: Text.ElideRight
                            }

                            Rectangle {
                                width: parent.width
                                implicitHeight: navHandoffText.implicitHeight + 14
                                radius: 8
                                color: "#0f1720"
                                border.color: "#1e2c3b"
                                border.width: 1
                                Text {
                                    id: navHandoffText
                                    anchors.left: parent.left
                                    anchors.right: parent.right
                                    anchors.top: parent.top
                                    anchors.margins: 7
                                    text: "Map Handoff: " + (ph.last_nav_handoff || "None")
                                    color: "#a8b7c6"
                                    font.pixelSize: 11
                                    wrapMode: Text.Wrap
                                }
                            }

                            Rectangle {
                                width: parent.width
                                implicitHeight: authResText.implicitHeight + 14
                                radius: 8
                                color: "#0f1720"
                                border.color: root.toneColor(ph.last_auth_tone || "muted")
                                border.width: 1
                                Text {
                                    id: authResText
                                    anchors.left: parent.left
                                    anchors.right: parent.right
                                    anchors.top: parent.top
                                    anchors.margins: 7
                                    text: "Auth Token: " + (ph.last_auth_result || "Not requested")
                                    color: root.toneColor(ph.last_auth_tone || "muted")
                                    font.pixelSize: 11
                                    wrapMode: Text.Wrap
                                }
                            }
                        }
                    }
                }

                // Bottom Row: ANCS Notifications + Simulated Location/GPS
                Flow {
                    width: parent.width
                    spacing: 12

                    // ANCS Notifications Card
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.54
                        implicitHeight: notifCardCol.implicitHeight + 24
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            id: notifCardCol
                            anchors.left: parent.left
                            anchors.right: parent.right
                            anchors.top: parent.top
                            anchors.margins: 12
                            spacing: 8

                            Text {
                                width: parent.width
                                text: "iPhone Notifications (BLE ANCS) · " + ((ph.notifications && ph.notifications.length) ? ph.notifications.length : 0)
                                color: "#e7edf4"
                                font.pixelSize: 14
                                font.bold: true
                            }

                            Text {
                                visible: !ph.notifications || ph.notifications.length === 0
                                width: parent.width
                                text: "No active notifications. Send one from your iPhone or via `iphone-sim notify`."
                                color: "#7f93a8"
                                font.pixelSize: 12
                                wrapMode: Text.Wrap
                            }

                            Repeater {
                                model: ph.notifications ? ph.notifications : ([])
                                delegate: Rectangle {
                                    required property var modelData
                                    width: parent.width
                                    implicitHeight: notifRowCol.implicitHeight + 16
                                    radius: 8
                                    color: "#0f1720"
                                    border.color: "#1e2c3b"
                                    border.width: 1

                                    Column {
                                        id: notifRowCol
                                        anchors.left: parent.left
                                        anchors.right: parent.right
                                        anchors.top: parent.top
                                        anchors.margins: 8
                                        spacing: 4

                                        Row {
                                            width: parent.width
                                            spacing: 8
                                            Text {
                                                text: "[" + modelData.category + "] " + modelData.app_name + " — " + modelData.title
                                                color: "#e7edf4"
                                                font.pixelSize: 12
                                                font.bold: true
                                                width: parent.width - 148
                                                elide: Text.ElideRight
                                            }
                                            Rectangle {
                                                height: 22
                                                width: 68
                                                radius: 5
                                                color: "#142922"
                                                border.color: "#34d399"
                                                border.width: 1
                                                Text {
                                                    anchors.centerIn: parent
                                                    text: modelData.positive_label
                                                    color: "#34d399"
                                                    font.pixelSize: 10
                                                    font.bold: true
                                                }
                                                MouseArea {
                                                    anchors.fill: parent
                                                    cursorShape: Qt.PointingHandCursor
                                                    onClicked: examplesModel.dispatch({
                                                        module: "phone_connectivity",
                                                        action: "notification_action",
                                                        uid: modelData.uid,
                                                        notif_action: "positive"
                                                    })
                                                }
                                            }
                                            Rectangle {
                                                height: 22
                                                width: 64
                                                radius: 5
                                                color: "#22181c"
                                                border.color: "#f87171"
                                                border.width: 1
                                                Text {
                                                    anchors.centerIn: parent
                                                    text: "Dismiss"
                                                    color: "#f87171"
                                                    font.pixelSize: 10
                                                    font.bold: true
                                                }
                                                MouseArea {
                                                    anchors.fill: parent
                                                    cursorShape: Qt.PointingHandCursor
                                                    onClicked: examplesModel.dispatch({
                                                        module: "phone_connectivity",
                                                        action: "notification_action",
                                                        uid: modelData.uid,
                                                        notif_action: "dismiss"
                                                    })
                                                }
                                            }
                                        }

                                        Text {
                                            width: parent.width
                                            text: modelData.message
                                            color: "#94a3b8"
                                            font.pixelSize: 11
                                            wrapMode: Text.Wrap
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Simulated Location / GNSS Card
                    Rectangle {
                        width: contentArea.narrowLayout ? parent.width : (parent.width - 12) * 0.46
                        implicitHeight: locCardCol.implicitHeight + 24
                        radius: 10
                        color: "#141e29"
                        border.color: "#223142"
                        border.width: 1

                        Column {
                            id: locCardCol
                            anchors.left: parent.left
                            anchors.right: parent.right
                            anchors.top: parent.top
                            anchors.margins: 12
                            spacing: 8

                            Row {
                                width: parent.width
                                Text {
                                    width: parent.width - 88
                                    text: "Location Feed (location_ipc)"
                                    color: "#e7edf4"
                                    font.pixelSize: 14
                                    font.bold: true
                                    elide: Text.ElideRight
                                }
                                Text {
                                    width: 88
                                    horizontalAlignment: Text.AlignRight
                                    text: ph.location_status || "—"
                                    color: root.toneColor(ph.location_tone || "muted")
                                    font.pixelSize: 12
                                    font.bold: true
                                }
                            }

                            Text {
                                width: parent.width
                                text: (ph.location_source || "—") + " · " + (ph.location_device || "—")
                                color: "#7f93a8"
                                font.pixelSize: 12
                                elide: Text.ElideRight
                            }

                            Rectangle {
                                width: parent.width
                                implicitHeight: locGrid.implicitHeight + 16
                                radius: 8
                                color: "#0f1720"
                                border.color: "#1e2c3b"
                                border.width: 1

                                Column {
                                    id: locGrid
                                    anchors.left: parent.left
                                    anchors.right: parent.right
                                    anchors.top: parent.top
                                    anchors.margins: 8
                                    spacing: 4

                                    Text {
                                        text: "Coords:  " + (ph.lat_label || "—") + ", " + (ph.lon_label || "—")
                                        color: "#ffffff"
                                        font.pixelSize: 12
                                        font.bold: true
                                    }
                                    Text {
                                        text: "Speed:   " + (ph.speed_label || "—") + "   Heading: " + (ph.heading_label || "—")
                                        color: "#a8b7c6"
                                        font.pixelSize: 12
                                    }
                                    Text {
                                        text: "Quality: " + (ph.accuracy_label || "—") + " · " + (ph.satellites_label || "—")
                                        color: "#38bdf8"
                                        font.pixelSize: 11
                                    }
                                }
                            }

                            Text {
                                width: parent.width
                                text: "Control GNSS PTY externally via `iphone-sim gps <pause|stale|detach|jump>`"
                                color: "#7f93a8"
                                font.pixelSize: 11
                                wrapMode: Text.Wrap
                            }
                        }
                    }
                }
            }
        }
    }
}
