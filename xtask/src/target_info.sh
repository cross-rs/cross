#!/usr/bin/env bash
#
# prints the versions of the toolchain and tools in a cross image, one
# `key=value` line each, leaving out what the image doesn't have:
#       libc=1.2.5
#       cc=14.4.0
#       cxx=true
#
# `build-docker-image` stores these as `org.cross-rs.version.<key>` labels.
# to run it against an image by hand:
#       docker run --rm -e TARGET=aarch64-unknown-linux-musl \
#           -v "$PWD/xtask/src/target_info.sh:/probe.sh:ro" \
#           ghcr.io/cross-rs/aarch64-unknown-linux-musl:main bash /probe.sh
# or `cargo xtask target-info --probe aarch64-unknown-linux-musl`.
# set `VERBOSE=1` to trace the commands.

set -eEo pipefail
trap 'echo "target_info.sh: line ${LINENO}: \`${BASH_COMMAND}\` failed for ${target}" 1>&2' ERR

if [[ "${VERBOSE}" == 1 ]]; then
    set -x
fi

# === target ===

# shellcheck disable=SC2153
target="${TARGET}"
arch="${target//-*/}"
sysroot="${CROSS_SYSROOT%/}"
compiler_suffix="${target//-/_}"
cc_var="CC_${compiler_suffix}"
cxx_var="CXX_${compiler_suffix}"

# the arch as used in the `qemu-<arch>` binary names
qarch="${arch}"
case "${arch}" in
    arm* | thumb*)
        qarch="arm"
        ;;
    i*86)
        qarch="i386"
        ;;
    powerpc)
        qarch="ppc"
        ;;
    powerpc64)
        qarch="ppc64"
        ;;
    powerpc64le)
        qarch="ppc64le"
        ;;
    riscv64*)
        qarch="riscv64"
        ;;
esac

# === helpers ===

extract_regex_version() {
    # executing shared libraries outputs to stderr, rest to stdout
    version="$($1 --version 2>&1 || true)"
    if [[ "${version}" =~ $2 ]]; then
        echo "${BASH_REMATCH[1]}"
    else
        echo "Unable to match $3 version info for ${target}: \`${version%%$'\n'*}\`" 1>&2
        exit 1
    fi
}

max_glibc_version() {
    # glibc versions have the following format:
    #   `libc-$major-$minor.so.$abi`, where the `.$abi` may be optional.
    # shellcheck disable=SC2207
    local -a paths=( $(ls "${1}"/libc-[0-9]*.[0-9]*.so* 2>/dev/null || true)  )
    # shellcheck disable=SC2128
    if [ -z "$paths" ]; then
        # glibc 2.34+ no longer installs `libc-X.Y.so`, read its banner instead
        if [ -f "${1}/libc.so.6" ]; then
            grep -aoE "release version [0-9]+\.[0-9]+" "${1}/libc.so.6" | head -n 1 | cut -d ' ' -f 3
        fi
        return 0
    fi
    local major=0
    local minor=0
    local version
    local x
    local y
    local is_larger

    for i in "${!paths[@]}"; do
        file=$(basename "${paths[$i]}")
        version="${file//libc-/}"
        x=$(echo "${version}" | cut -d '.' -f 1)
        y=$(echo "${version}" | cut -d '.' -f 2)
        is_larger=

        if [ "${x}" -gt "${major}" ]; then
            is_larger=1
        elif [ "${x}" -eq "${major}" ] && [ "${y}" -gt "${minor}" ]; then
            is_larger=1
        fi

        if [ -n "${is_larger}" ]; then
            major="${x}"
            minor="${y}"
        fi
    done

    echo "${major}.${minor}"
}

# strips the epoch and debian revision, `1:18.1.3-1ubuntu1` -> `18.1.3`
clean_package_version() {
    if [[ "${1}" =~ ^([0-9]+:)?([0-9]+\.[0-9]+(\.[0-9]+)?) ]]; then
        echo "${BASH_REMATCH[2]}"
    fi
}

# the version of the debian package that installed the given command
package_version() {
    local path
    local package
    path=$(readlink -f "$(command -v "${1}")")
    package=$(dpkg -S "${path}" | head -n 1 | cut -d ':' -f 1)
    clean_package_version "$(dpkg-query --showformat='${Version}' --show "${package}")"
}

print_version() {
    if [ -n "${2}" ]; then
        echo "${1}=${2}"
    fi
}

readelf_all() {
    # weirdly, readelf -a can produce a non-zero error code.
    readelf -a "$1" || true
}

# the highest version in the parts of `readelf -a` that match the pattern
readelf_libc_version() {
    readelf_all "${1}" | grep -oE "${2}" | grep -oE "[0-9]+(\.[0-9]+)+" | sort -V | tail -n 1
}

# === compiler ===

select_compilers() {
    case "${target}" in
        x86_64-unknown-linux-gnu)
            cc_bin="gcc"
            cxx_bin="g++"
            ;;
        thumb*-none-eabi* | arm*-none-eabi*)
            cc_bin=arm-none-eabi-gcc
            cxx_bin=arm-none-eabi-g++
            ;;
        *-*-emscripten)
            cc_bin="${EMSDK}/upstream/bin/clang"
            cxx_bin="${cc_bin}"
            ;;
        *)
            cc_bin="${!cc_var}"
            cxx_bin="${!cxx_var}"
            ;;
    esac
}

detect_cc() {
    local cc_regex
    local cc_version
    cc_version=$("${cc_bin}" --version 2>&1 | head -n 1 || true)
    if [[ "${cc_version}" == *clang* ]]; then
        cc_family=clang
    else
        cc_family=gcc
    fi
    case "${target}" in
        *-*-android*)
            cc_regex=".* clang version ([0-9]+.[0-9]+.[0-9]+) .*"
            ;;
        *-*-*-musl*)
            cc_regex=".*gcc \(.*\) ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *-*-linux-gnu*)
            cc_regex=".*gcc \(.*\) ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *-*-windows-gnu*)
            # MinGW's gcc only reports its major version, eg: 13-posix
            cc=$(package_version "${cc_bin}")
            return
            ;;
        *-*-freebsd)
            cc_regex=".*gcc \(GCC\) ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *-*-netbsd)
            cc_regex=".*gcc \(.*\) ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *-*-dragonfly)
            cc_regex=".*gcc \(GCC\) ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *-*-solaris)
            cc_regex=".*gcc \(GCC\) ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *-*-illumos)
            cc_regex=".*gcc \(GCC\) ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *-*-emscripten)
            cc_regex="clang version ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *-none-*)
            cc_regex=".*gcc \(.*\) ([0-9]+.[0-9]+.[0-9]+).*"
            ;;
        *)
            echo "TODO: Currently unsupported"  1>&2
            exit 1
            ;;
    esac
    cc=$(extract_regex_version "${cc_bin}" "${cc_regex}" compiler)
}

detect_cxx() {
    local cxx_flags=()
    if ! command -v "${cxx_bin}" &>/dev/null; then
        return
    fi
    # test we can compile a c++ program that requires the c++ stdlib
    cat <<EOT >> main.cc
#include <iostream>
int main() {
    std::cout << "Testing this" << std::endl;
}
EOT
    if [[ "${target}" == *-none-* ]]; then
        cxx_flags=("${cxx_flags[@]}" "-nostartfiles")
    fi
    if [[ "${target}" == *-*-emscripten ]]; then
        # need to switch to the real c++ compiler here, not the wrapper
        cxx_bin=emcc
        # shellcheck disable=SC2206
        cxx_flags=($EMCC_CFLAGS)
    fi
    if "${cxx_bin}" "${cxx_flags[@]}" main.cc >/dev/null 2>&1; then
        cxx=true
    fi
}

# === libc ===

detect_libc() {
    local libdir
    local libc_cmd
    local libc_regex
    local version
    local pkg
    case "${target}" in
        *-*-android*)
            android_api="${CROSS_ANDROID_SDK:-}"
            case "${android_api}" in
                21) libc=5.0 ;;
                22) libc=5.1 ;;
                23) libc=6.0 ;;
                24) libc=7.0 ;;
                25) libc=7.1 ;;
                26) libc=8.0 ;;
                27) libc=8.1 ;;
                28) libc=9 ;;
                29) libc=10 ;;
                30) libc=11 ;;
                31) libc=12 ;;
                32) libc=12L ;;
                33) libc=13 ;;
            esac
            ;;
        *-*-*-musl*)
            if [ -n "${sysroot}" ]; then
                libdir="${sysroot}/usr/lib"
            else
                libdir="/usr/local/${!cc_var//-gcc/}/lib"
            fi
            libc_regex=".*Version ([0-9]+.[0-9]+.[0-9]+).*"
            if [[ "${arch}" = i[3-7]86 ]] || [ "${arch}" == x86_64 ]; then
                libc_cmd="${libdir}/libc.so"
            else
                libc_cmd="qemu-${qarch} ${libdir}/libc.so"
                if ! command -v "qemu-${qarch}" &>/dev/null; then
                    echo "Unable to get qemu version for ${target}: qemu not found." 1>&2
                    exit 1
                fi
            fi
            libc=$(extract_regex_version "${libc_cmd}" "${libc_regex}" libc)
            ;;
        *-*-linux-gnu*)
            libdir=$(dirname "$(readlink -f "$("${cc_bin}" -print-file-name=libc.so.6)")")
            libc=$(max_glibc_version "${libdir}")
            ;;
        *-*-windows-gnu)
            libc=$(grep -E "define __MINGW64_VERSION_(MAJOR|MINOR|BUGFIX) " "${sysroot}/include/_mingw_mac.h" \
                | awk '{ print $3 }' | paste -sd . -)
            ;;
        *-*-freebsd)
            # we write the FreeBSD version to /opt/freebsd-version
            # the symbol versioning can be found here:
            #   https://wiki.freebsd.org/SymbolVersioning
            version=$(cat /opt/freebsd-version)
            if [[ "${version}" =~ ([0-9]+)\.([0-9]+)" ("[A-Za-z0-9]+")" ]]; then
                case "${BASH_REMATCH[1]}" in
                    7)
                        libc="1.0"
                        ;;
                    8)
                        libc="1.1"
                        ;;
                    9)
                        libc="1.2"
                        ;;
                    10)
                        libc="1.3"
                        ;;
                    11)
                        libc="1.4"
                        ;;
                    12)
                        libc="1.5"
                        ;;
                    13)
                        libc="1.6"
                        ;;
                    14)
                        libc="1.7"
                        ;;
                    *)
                        echo "Invalid FreeBSD version, got ${BASH_REMATCH[1]}.${BASH_REMATCH[2]}." 1>&2
                        exit 1
                        ;;
                esac
            else
                echo "Unable to get libc version for ${target}: invalid FreeBSD release found." 1>&2
                exit 1
            fi
            ;;
        *-*-netbsd)
            libc=$(readelf_libc_version "${sysroot}/lib/libc.so" "NetBSD[[:space:]]+0x[0-9a-f]+[[:space:]]+IDENT [0-9]+ \([0-9.]+\)")
            ;;
        *-*-dragonfly)
            # we write the Dragonfly version to /opt/dragonfly-version
            version=$(cat /opt/dragonfly-version)
            if [[ "${version}" =~ ([0-9]+)\.([0-9]+)\.([0-9]+)"_REL" ]]; then
                libc="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.${BASH_REMATCH[3]}"
            else
                echo "Unable to get libc version for ${target}: invalid Dragonfly release found." 1>&2
                exit 1
            fi
            ;;
        *-*-solaris | *-*-illumos)
            libc=$(readelf_libc_version "${sysroot}/lib/libc.so" "ABS SUNW_[0-9.]+")
            ;;
        *-*-emscripten)
            # we want the emsdk version, which is the image version
            libc_cmd=emcc
            libc_regex="emcc \(.* GNU ld) ([0-9]+.[0-9]+.[0-9]+).*"
            libc=$(extract_regex_version "${libc_cmd}" "${libc_regex}" libc)
            ;;
        thumb*-none-eabi* | arm*-none-eabi*)
            # newlib kinda sucks. just query for the install package
            pkg=$(dpkg --get-selections | grep -v deinstall | grep newlib | head -n 1)
            pkg=$(echo "${pkg}" | cut -f 1)
            version=$(dpkg-query --showformat='${Version}' --show "${pkg}")
            if [[ "${version}" =~ ([0-9]+)"."([0-9]+)"."([0-9]+)[^0-9].* ]]; then
                libc="${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.${BASH_REMATCH[3]}"
            else
                echo "Unable to get libc version for ${target}: invalid THUMB release found." 1>&2
                exit 1
            fi
            ;;
        *)
            echo "TODO: Currently unsupported" 1>&2
            exit 1
            ;;
    esac
}

# === other tools ===

detect_qemu() {
    if command -v "qemu-${qarch}" &>/dev/null; then
        qemu=$(extract_regex_version "qemu-${qarch}" "qemu-${qarch} version ([0-9]+.[0-9]+.[0-9]+).*" qemu)
    fi
}

detect_wine() {
    if command -v wine &>/dev/null; then
        wine=$(extract_regex_version wine "wine-([0-9]+\.[0-9]+(\.[0-9]+)?)" wine)
    fi
}

detect_gfortran() {
    local fc_bin="${cc_bin/gcc/gfortran}"
    if [[ "${cc_bin}" == *gcc* ]] && command -v "${fc_bin}" &>/dev/null; then
        # gcc 7+ uses `-dumpfullversion`, older ones fall back to `-dumpversion`
        gfortran=$("${fc_bin}" -dumpfullversion -dumpversion)
        if [[ "${gfortran}" != *.* ]]; then
            gfortran=$(package_version "${fc_bin}")
        fi
    fi
}

detect_os() {
    # shellcheck source=/dev/null
    os=$(. /etc/os-release && echo "${ID} ${VERSION_ID}")
}

detect_binutils() {
    local ld_bin="${CROSS_TOOLCHAIN_PREFIX:-}ld"
    local ld_version
    local last
    if [[ "${target}" == *-emscripten ]] || ! command -v "${ld_bin}" &>/dev/null; then
        return
    fi
    ld_version=$("${ld_bin}" --version | head -n 1)
    if [[ "${ld_version}" != "GNU ld"* ]]; then
        return
    fi
    # the version is the last word of `ld --version`; snapshot builds append a
    # date (eg 2.47.20260726), which is dropped
    binutils="${ld_version##* }"
    binutils="${binutils%%-*}"
    last="${binutils##*.}"
    if [ "${#last}" -eq 8 ]; then
        binutils="${binutils%.*}"
    fi
}

detect_cmake() {
    if command -v cmake &>/dev/null; then
        cmake=$(cmake --version | head -n 1 | grep -oE "[0-9]+\.[0-9]+\.[0-9]+")
    fi
}

detect_libclang() {
    if command -v dpkg-query &>/dev/null; then
        # one line per matching package, eg:
        #       install ok installed 1:18.1.3-1ubuntu1
        libclang=$(dpkg-query --showformat='${Status} ${Version}\n' --show 'libclang-[0-9]*-dev' 2>/dev/null \
            | grep "^install ok installed" | cut -d ' ' -f 4 | sort -V | tail -n 1 || true)
        libclang=$(clean_package_version "${libclang}")
    elif command -v rpm &>/dev/null; then
        libclang=$(rpm -q --queryformat '%{VERSION}' clang-devel 2>/dev/null || true)
    fi
}

# === main ===

cc_bin=
cxx_bin=
libc=
cc=
cc_family=
cxx=
qemu=
wine=
gfortran=
os=
binutils=
cmake=
libclang=
android_api=

select_compilers
detect_cc
detect_cxx
detect_libc
detect_qemu
detect_wine
detect_gfortran
detect_os
detect_binutils
detect_cmake
detect_libclang

print_version libc "${libc}"
print_version cc "${cc}"
print_version cc-family "${cc_family}"
print_version cxx "${cxx}"
print_version qemu "${qemu}"
print_version wine "${wine}"
print_version gfortran "${gfortran}"
print_version os "${os}"
print_version binutils "${binutils}"
print_version cmake "${cmake}"
print_version libclang "${libclang}"
print_version android-api "${android_api}"
