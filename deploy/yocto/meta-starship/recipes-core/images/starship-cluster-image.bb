SUMMARY = "Starship Minimal Hardened Read-Only Automotive Cluster Image"
DESCRIPTION = "Tiny, reproducible, read-only ARM64 automotive instrument cluster \
image built directly on Poky + meta-starship without Automotive Grade Linux (AGL) \
infotainment bloat. Produces immutable EROFS / SquashFS rootfs artifacts with \
SPDX SBOM support, hardware watchdog supervision, and zero SSH or debug shells."

LICENSE = "MIT"

inherit core-image

# Immutable read-only rootfs; explicitly exclude SSH, package-management, and debug-tweaks
IMAGE_FEATURES = "read-only-rootfs"
EXTRA_IMAGE_FEATURES = ""

# Immutable block filesystem outputs (EROFS primary, SquashFS-XZ fallback)
IMAGE_FSTYPES = "erofs squashfs-xz"

# Strip localization bloat and non-essential package recommendations
IMAGE_LINGUAS = ""
NO_RECOMMENDATIONS = "1"
BAD_RECOMMENDATIONS += " \
    openssh \
    openssh-sshd \
    openssh-scp \
    openssh-sftp-server \
    dropbear \
    packagegroup-core-ssh-openssh \
    packagegroup-core-ssh-dropbear \
"

# Minimal production Cluster payload: boot core + Starship + Wayland/Mesa/Qt6 + watchdog
IMAGE_INSTALL = " \
    packagegroup-core-boot \
    starship-cluster \
    weston \
    mesa \
    mesa-megadriver \
    qtbase \
    qtdeclarative \
    qtwayland \
    wayland \
    seatd \
    eudev \
    fontconfig \
    ttf-dejavu-sans \
    watchdog \
    socat \
    iproute2 \
    ${CORE_IMAGE_EXTRA_INSTALL} \
"

# SBOM / SPDX compliance readiness (activate INHERIT += "create-spdx" in local.conf)
SPDX_INCLUDE_SOURCES ?= "0"
CREATE_SPDX_ARCHIVE_PACKAGED ?= "1"

# Post-process rootfs: lock root account, disable interactive serial getty,
# install read-only fstab, and verify zero forbidden SSH/dev artifacts survived.
starship_cluster_harden_rootfs() {
    # Lock root login password
    if [ -f "${IMAGE_ROOTFS}${sysconfdir}/shadow" ]; then
        sed -i 's/^root:[^:]*:/root:!:/' "${IMAGE_ROOTFS}${sysconfdir}/shadow"
    fi

    # Strip interactive serial/tty getty login entries
    if [ -f "${IMAGE_ROOTFS}${sysconfdir}/inittab" ]; then
        sed -i '/getty/d' "${IMAGE_ROOTFS}${sysconfdir}/inittab"
    fi
    rm -f "${IMAGE_ROOTFS}${sysconfdir}/systemd/system/getty.target.wants/"* \
          "${IMAGE_ROOTFS}${sysconfdir}/systemd/system/multi-user.target.wants/serial-getty@"*

    # Enforce read-only rootfs + bounded volatile tmpfs fstab
    cat > "${IMAGE_ROOTFS}${sysconfdir}/fstab" <<'EOF'
/dev/root           /             auto     ro,noatime                                       0  0
proc                /proc         proc     defaults,nosuid,nodev,noexec,hidepid=2           0  0
sysfs               /sys          sysfs    defaults,nosuid,nodev,noexec                     0  0
devtmpfs            /dev          devtmpfs defaults,nosuid,noexec,mode=0755                 0  0
tmpfs               /dev/shm      tmpfs    rw,nosuid,nodev,noexec,noatime,mode=1777,size=64M 0 0
tmpfs               /run          tmpfs    rw,nosuid,nodev,noexec,noatime,mode=0755,size=32M  0  0
tmpfs               /tmp          tmpfs    rw,nosuid,nodev,noexec,noatime,mode=1777,size=64M  0  0
tmpfs               /var/tmp      tmpfs    rw,nosuid,nodev,noexec,noatime,mode=1777,size=16M  0  0
tmpfs               /var/log      tmpfs    rw,nosuid,nodev,noexec,noatime,mode=0755,size=16M  0  0
EOF

    # Fail closed if SSH daemons or dev-overlay scripts ever enter the production image
    for forbidden in \
        "${IMAGE_ROOTFS}/usr/sbin/sshd" \
        "${IMAGE_ROOTFS}/usr/sbin/dropbear" \
        "${IMAGE_ROOTFS}/etc/ssh" \
        "${IMAGE_ROOTFS}/etc/init.d/starship-dev-overlay"; do
        if [ -e "${forbidden}" ]; then
            bbfatal "Forbidden production artifact found in cluster rootfs: ${forbidden}"
        fi
    done
}

ROOTFS_POSTPROCESS_COMMAND += "starship_cluster_harden_rootfs; "
