#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

ALPINE_BRANCH="${STARSHIP_ALPINE_BRANCH:-v3.24}"
QEMU_ROOT="${STARSHIP_QEMU_ROOT:-.protostar/qemu}"
SYSROOT_ABS="${PWD}/${QEMU_ROOT}/musl-sysroot"
STAMP_FILE="${SYSROOT_ABS}/.stamp-${ALPINE_BRANCH}-qt6-seccomp"
CC_WRAPPER="${PWD}/${QEMU_ROOT}/musl-cc.sh"
CXX_WRAPPER="${PWD}/${QEMU_ROOT}/musl-cxx.sh"

mkdir -p "${QEMU_ROOT}"

if ! rustup target list --installed | grep -qx "x86_64-unknown-linux-musl"; then
    rustup target add x86_64-unknown-linux-musl
fi

if [ ! -f "${STAMP_FILE}" ]; then
    echo "Preparing Alpine ${ALPINE_BRANCH} musl+Qt6+libseccomp sysroot in ${SYSROOT_ABS}..."
    rm -rf "${SYSROOT_ABS}"
    mkdir -p "${SYSROOT_ABS}"
    python3 - "${ALPINE_BRANCH}" "${SYSROOT_ABS}" <<'PY'
import io, os, re, sys, tarfile, urllib.request

branch, sysroot = sys.argv[1], sys.argv[2]
pkgs = {}
provides = {}

for repo in ("main", "community"):
    base = f"https://dl-cdn.alpinelinux.org/alpine/{branch}/{repo}/x86_64/"
    data = urllib.request.urlopen(base + "APKINDEX.tar.gz", timeout=30).read()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tf:
        idx = tf.extractfile("APKINDEX").read().decode("utf-8")
    for block in idx.strip().split("\n\n"):
        info = {}
        for line in block.splitlines():
            k, _, v = line.partition(":")
            info[k] = v
        name = info.get("P")
        ver = info.get("V")
        if not name or not ver:
            continue
        deps = info.get("D", "").split()
        pkgs[name] = (base, ver, deps)
        provides.setdefault(name, name)
        for prov in info.get("p", "").split():
            pname = re.split(r"[=<>~]", prov, maxsplit=1)[0]
            provides.setdefault(pname, name)

skip = {
    "mesa-rusticl", "clang22-libs", "clang22-headers", "llvm22-libs",
    "qt6-qtbase-mysql", "qt6-qtbase-odbc", "qt6-qtbase-postgresql",
    "mariadb-dev", "mariadb-common", "mariadb-connector-c", "mariadb-connector-c-dev",
    "libpq-dev", "libpq", "unixodbc-dev", "unixodbc",
    "cups-dev", "cups-libs", "at-spi2-core-dev", "at-spi2-core-libs",
    "tzdata",
}

roots = [
    "musl",
    "musl-dev",
    "libseccomp",
    "libseccomp-dev",
    "libxkbcommon",
    "libxkbcommon-dev",
    "libgcc",
    "libstdc++",
    "libstdc++-dev",
    "wayland-libs-client",
    "wayland-dev",
    "mesa-dev",
    "vulkan-headers",
    "qt6-qtbase",
    "qt6-qtbase-dev",
    "qt6-qtbase-wayland",
    "qt6-qtdeclarative",
    "qt6-qtdeclarative-dev",
    "qt6-qtwayland",
    "qt6-qtwayland-dev",
]

seen = set()
ordered = []
queue = list(roots)
while queue:
    req = queue.pop(0)
    if req.startswith(("!", "/")):
        continue
    key = re.split(r"[=<>~]", req, maxsplit=1)[0]
    pkg = key if key in pkgs else provides.get(key)
    if not pkg or pkg in seen or pkg in skip:
        continue
    seen.add(pkg)
    ordered.append(pkg)
    queue.extend(pkgs[pkg][2])

for pkg in ordered:
    base, ver, _ = pkgs[pkg]
    url = f"{base}{pkg}-{ver}.apk"
    print(f"  fetching {pkg}-{ver}.apk", flush=True)
    apk = urllib.request.urlopen(url, timeout=120).read()
    with tarfile.open(fileobj=io.BytesIO(apk), mode="r:gz") as atf:
        for member in atf.getmembers():
            if member.name.startswith("."):
                continue
            atf.extract(member, sysroot, filter="tar")
PY
    touch "${STAMP_FILE}"
fi

CXX_INC_FLAGS=""
for dir in "${SYSROOT_ABS}/usr/include/c++"/*; do
    if [ -d "${dir}" ]; then
        CXX_INC_FLAGS="-isystem ${dir} -isystem ${dir}/x86_64-alpine-linux-musl"
        break
    fi
done

cat > "${CC_WRAPPER}" <<EOF
#!/usr/bin/env bash
exec clang --target=x86_64-alpine-linux-musl --sysroot="${SYSROOT_ABS}" -Wno-unused-command-line-argument -fuse-ld=lld -Wl,--dynamic-linker=/lib/ld-musl-x86_64.so.1 -L"${SYSROOT_ABS}/usr/lib" -L"${SYSROOT_ABS}/lib" "\$@"
EOF
chmod 0755 "${CC_WRAPPER}"

cat > "${CXX_WRAPPER}" <<EOF
#!/usr/bin/env bash
exec clang++ --target=x86_64-alpine-linux-musl --sysroot="${SYSROOT_ABS}" -stdlib=libstdc++ ${CXX_INC_FLAGS} -Wno-unused-command-line-argument -fuse-ld=lld -Wl,--dynamic-linker=/lib/ld-musl-x86_64.so.1 -L"${SYSROOT_ABS}/usr/lib" -L"${SYSROOT_ABS}/lib" "\$@"
EOF
chmod 0755 "${CXX_WRAPPER}"

export PKG_CONFIG_SYSROOT_DIR="${SYSROOT_ABS}"
export PKG_CONFIG_PATH="${SYSROOT_ABS}/usr/lib/pkgconfig:${SYSROOT_ABS}/usr/share/pkgconfig"
export PKG_CONFIG_ALLOW_CROSS=1
export CC_x86_64_unknown_linux_musl="${CC_WRAPPER}"
export CXX_x86_64_unknown_linux_musl="${CXX_WRAPPER}"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="${CC_WRAPPER}"
export RUSTFLAGS="-C target-feature=-crt-static -C linker-flavor=gcc ${RUSTFLAGS:-}"

exec cargo build --locked --target x86_64-unknown-linux-musl "$@"
