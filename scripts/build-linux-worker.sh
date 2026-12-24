#!/usr/bin/env bash
# Development artifact for Linux amd64. Run from the repository root.
set -euo pipefail
export LC_ALL=C SQLX_OFFLINE=true
target=x86_64-unknown-linux-musl
bin=target/$target/release/lvk-worker
export LVK_MUSL_CC=${CC_x86_64_unknown_linux_musl:-musl-gcc}
cc=$LVK_MUSL_CC
export CC_x86_64_unknown_linux_musl="$PWD/scripts/worker-musl-gcc"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=${CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER:-$cc}

# SQLite's build-time bindgen runs on the host and needs the target headers.
if [[ -d /usr/include/x86_64-linux-musl ]]; then
    export BINDGEN_EXTRA_CLANG_ARGS_x86_64_unknown_linux_musl=${BINDGEN_EXTRA_CLANG_ARGS_x86_64_unknown_linux_musl:--isystem /usr/include/x86_64-linux-musl}
fi
# Debian's musl-tools omits the Linux UAPI headers used by AWS-LC.
# Expose only those directories, keeping glibc headers out of the search path.
if ! "$cc" -E -include linux/random.h -x c /dev/null &>/dev/null; then
    headers=target/$target/uapi
    mkdir -p "$headers"
    for dir in /usr/include/{linux,asm-generic,x86_64-linux-gnu/asm}; do
        test -d "$dir"
        ln -sfnT "$dir" "$headers/${dir##*/}"
    done
    export CFLAGS_x86_64_unknown_linux_musl="${CFLAGS_x86_64_unknown_linux_musl:-} -isystem $PWD/$headers"
fi

time node scripts/dev-cargo.mjs --purpose stable build --locked -p lvk-worker --target "$target"

header=$(readelf -hW "$bin")
segments=$(readelf -lW "$bin")
dynamic=$(readelf -dW "$bin")
if ! grep -Eq 'Class: +ELF64' <<<"$header" ||
   ! grep -Eq 'Machine: +Advanced Micro Devices X86-64' <<<"$header" ||
   grep -q 'INTERP' <<<"$segments" || grep -q '(NEEDED)' <<<"$dynamic"; then
    echo "Expected a static x86-64 ELF without PT_INTERP or DT_NEEDED" >&2
    exit 1
fi
"$bin" --version
stat -c '%n (%s bytes)' "$bin"
sha256sum "$bin"
