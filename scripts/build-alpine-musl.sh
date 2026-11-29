#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

ALPINE_BRANCH="${STARSHIP_ALPINE_BRANCH:-v3.24}"
QEMU_ROOT="${STARSHIP_QEMU_ROOT:-.protostar/qemu}"
SYSROOT_ABS="${PWD}/${QEMU_ROOT}/musl-sysroot"
STAMP_FILE="${SYSROOT_ABS}/.stamp-${ALPINE_BRANCH}"
CC_WRAPPER="${PWD}/${QEMU_ROOT}/musl-cc.sh"

mkdir -p "${QEMU_ROOT}"

if ! rustup target list --installed | grep -qx "x86_64-unknown-linux-musl"; then
    rustup target add x86_64-unknown-linux-musl
fi

if [ ! -f "${STAMP_FILE}" ]; then
    echo "Preparing Alpine ${ALPINE_BRANCH} musl sysroot in ${SYSROOT_ABS}..."
    rm -rf "${SYSROOT_ABS}"
    mkdir -p "${SYSROOT_ABS}"
    python3 - "${ALPINE_BRANCH}" "${SYSROOT_ABS}" <<'PY'
import io, os, sys, tarfile, urllib.request

branch, sysroot = sys.argv[1], sys.argv[2]
base = f"https://dl-cdn.alpinelinux.org/alpine/{branch}/main/x86_64/"
data = urllib.request.urlopen(base + "APKINDEX.tar.gz", timeout=30).read()
with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tf:
    idx = tf.extractfile("APKINDEX").read().decode("utf-8")

pkgs = {}
for block in idx.strip().split("\n\n"):
    info = {}
    for line in block.splitlines():
        k, _, v = line.partition(":")
        info[k] = v
    if "P" in info and "V" in info:
        pkgs[info["P"]] = info["V"]

needed = [
    "musl",
    "musl-dev",
    "libxkbcommon",
    "libxkbcommon-dev",
    "libgcc",
    "wayland-libs-client",
    "wayland-dev",
]
for pkg in needed:
    ver = pkgs.get(pkg)
    if not ver:
        raise SystemExit(f"Missing Alpine package {pkg} in {branch}")
    url = f"{base}{pkg}-{ver}.apk"
    print(f"  fetching {pkg}-{ver}.apk", flush=True)
    apk = urllib.request.urlopen(url, timeout=60).read()
    with tarfile.open(fileobj=io.BytesIO(apk), mode="r:gz") as atf:
        for member in atf.getmembers():
            if member.name.startswith("."):
                continue
            atf.extract(member, sysroot, filter="tar")
PY
    touch "${STAMP_FILE}"
fi

cat > "${CC_WRAPPER}" <<EOF
#!/usr/bin/env bash
exec clang --target=x86_64-alpine-linux-musl --sysroot="${SYSROOT_ABS}" -fuse-ld=lld -Wl,--dynamic-linker=/lib/ld-musl-x86_64.so.1 -L"${SYSROOT_ABS}/usr/lib" -L"${SYSROOT_ABS}/lib" "\$@"
EOF
chmod 0755 "${CC_WRAPPER}"

export PKG_CONFIG_SYSROOT_DIR="${SYSROOT_ABS}"
export PKG_CONFIG_PATH="${SYSROOT_ABS}/usr/lib/pkgconfig"
export PKG_CONFIG_ALLOW_CROSS=1
export CC_x86_64_unknown_linux_musl="${CC_WRAPPER}"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${CC_WRAPPER}"
export RUSTFLAGS="-C target-feature=-crt-static -C linker-flavor=gcc ${RUSTFLAGS:-}"

exec cargo build --locked --target x86_64-unknown-linux-musl "$@"
