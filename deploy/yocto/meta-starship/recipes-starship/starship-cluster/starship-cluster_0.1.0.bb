SUMMARY = "Starship Automotive Instrument Cluster Daemons and Shell"
DESCRIPTION = "Builds Starship's Rust automotive instrument cluster binaries \
(starship-vehicled, starshipd, starship-compositor, starship-shell, and \
starship-placeholder) in hardened release mode without dev-reload, installs \
service units, udev rules, vehicle policy, and provisions Starship's dedicated \
least-privilege UIDs/GIDs (10001..10006)."
HOMEPAGE = "https://github.com/lynatflyt/starship"
SECTION = "automotive/cluster"

LICENSE = "MIT | Apache-2.0"
LIC_FILES_CHKSUM = "file://Cargo.toml;beginline=18;endline=22;md5=ccad75d965833bc6c25c416be1a4c39d"

# Point SRC_URI at your pinned Starship git revision or use externalsrc in local.conf
# during local development:
#   INHERIT += "externalsrc"
#   EXTERNALSRC:pn-starship-cluster = "/path/to/starship"
SRC_URI = "git://github.com/lynatflyt/starship.git;protocol=https;branch=master"
SRCREV ?= "${AUTOREV}"

S = "${WORKDIR}/git"

inherit cargo pkgconfig useradd systemd

DEPENDS = " \
    libseccomp \
    libxkbcommon \
    qtbase \
    qtdeclarative \
    qtwayland \
    virtual/egl \
    virtual/libgles2 \
    wayland \
"

RDEPENDS:${PN} = " \
    fontconfig \
    libseccomp \
    libxkbcommon \
    qtbase \
    qtdeclarative \
    qtwayland \
    seatd \
    ttf-dejavu-sans \
    wayland \
"

# Production Cluster binaries only — strictly NO dev-reload feature and NO
# infotainment-only crates (starship-phoned, starship-api-examples).
STARSHIP_CLUSTER_CRATES = " \
    starship-vehicled \
    starshipd \
    starship-compositor \
    starship-shell \
    starship-placeholder \
"

CARGO_BUILD_FLAGS:append = " \
    --release \
    --locked \
    -p starship-vehicled \
    -p starshipd \
    -p starship-compositor \
    -p starship-shell \
    -p starship-placeholder \
"

# Explicit least-privilege identity table matching Starship's exact UIDs/GIDs (10001..10006)
USERADD_PACKAGES = "${PN}"

GROUPADD_PARAM:${PN} = " \
    -g 10001 starship-userland; \
    -g 10002 starship-cluster-vehicled; \
    -g 10003 starship-cluster-ui; \
    -g 10004 starship-display; \
    -g 10005 starship-infotainment-vehicled; \
    -g 10006 starship-vehicle-clients \
"

USERADD_PARAM:${PN} = " \
    --system --no-create-home --shell /sbin/nologin -u 10001 -g 10001 starship-userland; \
    --system --no-create-home --shell /sbin/nologin -u 10002 -g 10002 -G starship-vehicle-clients starship-cluster-vehicled; \
    --system --no-create-home --shell /sbin/nologin -u 10003 -g 10003 -G starship-vehicle-clients starship-cluster-ui; \
    --system --no-create-home --shell /sbin/nologin -u 10004 -g 10004 starship-display; \
    --system --no-create-home --shell /sbin/nologin -u 10005 -g 10005 -G starship-vehicle-clients starship-infotainment-vehicled \
"

SYSTEMD_PACKAGES = "${PN}"
SYSTEMD_SERVICE:${PN} = " \
    starship-vehicled.service \
    starshipd.service \
"
SYSTEMD_AUTO_ENABLE:${PN} = "enable"

do_compile:prepend() {
    case "${CARGO_BUILD_FLAGS}" in
        *dev-reload*)
            bbfatal "Forbidden Cargo feature 'dev-reload' detected in production starship-cluster build!"
            ;;
    esac
}

do_install() {
    install -d -m 0755 ${D}${bindir}
    for bin in ${STARSHIP_CLUSTER_CRATES}; do
        install -m 0755 ${B}/target/${CARGO_TARGET_SUBDIR}/release/${bin} ${D}${bindir}/${bin}
    done

    # Cluster vehicle telemetry access policy (readable by root and starship-vehicle-clients)
    install -d -m 0755 ${D}${sysconfdir}/starship
    install -m 0640 -o root -g starship-vehicle-clients \
        ${S}/config/cluster-vehicle-policy.json \
        ${D}${sysconfdir}/starship/vehicle-policy.json

    # ProtoStar MCU USB-Serial udev rule (OWNER=10002, GROUP=10006, MODE=0600)
    install -d -m 0755 ${D}${nonarch_base_libdir}/udev/rules.d
    install -m 0644 \
        ${S}/deploy/udev/99-starship-protostar.rules \
        ${D}${nonarch_base_libdir}/udev/rules.d/99-starship-protostar.rules

    # Kernel hardening sysctls
    install -d -m 0755 ${D}${sysconfdir}/sysctl.d
    install -m 0644 \
        ${S}/deploy/cluster-hardened/sysctl-cluster.conf \
        ${D}${sysconfdir}/sysctl.d/99-starship-cluster.conf

    # Install systemd service units (adapted to Yocto ${bindir} and production --drm)
    if ${@bb.utils.contains('DISTRO_FEATURES', 'systemd', 'true', 'false', d)}; then
        install -d -m 0755 ${D}${systemd_system_unitdir}
        install -m 0644 ${S}/deploy/systemd/starship-vehicled.service \
            ${D}${systemd_system_unitdir}/starship-vehicled.service
        install -m 0644 ${S}/deploy/systemd/starshipd.service \
            ${D}${systemd_system_unitdir}/starshipd.service
        install -m 0644 ${S}/deploy/systemd/starship-vehicle-failed.service \
            ${D}${systemd_system_unitdir}/starship-vehicle-failed.service

        sed -i -e "s|/usr/local/bin|${bindir}|g" \
            ${D}${systemd_system_unitdir}/starship-vehicled.service \
            ${D}${systemd_system_unitdir}/starshipd.service
        sed -i -e "s|--headless|--drm|g" \
            ${D}${systemd_system_unitdir}/starshipd.service

        # Enable hardware watchdog supervision in systemd PID 1
        install -d -m 0755 ${D}${sysconfdir}/systemd/system.conf.d
        cat > ${D}${sysconfdir}/systemd/system.conf.d/10-starship-watchdog.conf <<'EOF'
[Manager]
RuntimeWatchdogSec=15s
RebootWatchdogSec=30s
EOF
    fi

    # Install OpenRC init scripts when OpenRC/sysvinit is used (never starship-dev-overlay)
    if ${@bb.utils.contains('DISTRO_FEATURES', 'sysvinit', 'true', 'false', d)}; then
        install -d -m 0755 ${D}${sysconfdir}/init.d
        for svc in starship-board-net starship-vehicled starshipd; do
            install -m 0755 ${S}/deploy/openrc/${svc} ${D}${sysconfdir}/init.d/${svc}
            sed -i -e "s|/usr/local/bin|${bindir}|g" ${D}${sysconfdir}/init.d/${svc}
        done
        install -m 0755 ${S}/deploy/cluster-hardened/openrc/starship-watchdog \
            ${D}${sysconfdir}/init.d/starship-watchdog
    fi
}

FILES:${PN} += " \
    ${bindir}/starship-vehicled \
    ${bindir}/starshipd \
    ${bindir}/starship-compositor \
    ${bindir}/starship-shell \
    ${bindir}/starship-placeholder \
    ${sysconfdir}/starship/vehicle-policy.json \
    ${sysconfdir}/sysctl.d/99-starship-cluster.conf \
    ${sysconfdir}/systemd/system.conf.d/10-starship-watchdog.conf \
    ${nonarch_base_libdir}/udev/rules.d/99-starship-protostar.rules \
    ${systemd_system_unitdir}/starship-vehicle-failed.service \
"
