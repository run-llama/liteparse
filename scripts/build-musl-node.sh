#!/bin/sh
set -eux

# tesseract-rs compiles Tesseract with the C++ compiler the `cc` crate finds, which
# on Alpine is g++ with libstdc++. Up to 0.4 it chose clang++ with libc++ on musl by
# itself. The CXX/CXXFLAGS/CXXSTDLIB exports below keep that toolchain, so the .node
# depends on the same runtime libraries as before and the bundling further down is
# unchanged. That is why clang + libc++ are still installed here.
# Alpine's libc++ links against llvm-libunwind (NOT the GNU libunwind, which conflicts).
# The libc++ runtime depends on libc++abi.so.1 too; that .so is shipped in the
# `libc++` package itself (no separate apk needed at build time, but we DO need
# to bundle the .so next to the .node for runtime — see the ldd loop below).
# Static libs (openssl-libs-static, zlib-static) are required because musl rust defaults
# to crt-static for build scripts.
apk add --no-cache \
  build-base cmake git curl pkgconf perl \
  clang libc++-dev llvm-libunwind-dev \
  tesseract-ocr-dev leptonica-dev \
  openssl-dev openssl-libs-static zlib-static

curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain stable -t x86_64-unknown-linux-musl
. /root/.cargo/env

# napi produces a cdylib (.node) which MUST be dynamically linked against libc.
export RUSTFLAGS="-C target-feature=-crt-static"

# Build Tesseract's C++ with clang++ and libc++ (see the note at the top).
export CXX=clang++
export CXXFLAGS=-stdlib=libc++
export CXXSTDLIB=c++
npx napi build --cargo-cwd ../../crates/liteparse-napi --platform --release --js false --dts native.d.ts --target x86_64-unknown-linux-musl .

# The resulting .node has DT_NEEDED entries for the clang+libc++ runtime
# (libc++.so.1, libc++abi.so.1, libunwind.so.1) which are not present on stock
# node:20-alpine. Bundle them next to the .node so the $ORIGIN rpath
# (set by liteparse-napi/build.rs) finds them at dlopen time. Same pattern we
# use for libpdfium.so.
#
# We use `ldd` to discover the exact DT_NEEDED list rather than hard-coding it,
# so future toolchain changes (e.g. clang adding a new runtime dep) don't
# silently break the smoke test. Anything resolved under /usr/lib that isn't a
# core musl/libc/loader file gets copied.
NODE_FILE=$(ls liteparse.*.node | head -n1)
echo "DT_NEEDED for $NODE_FILE:"
ldd "$NODE_FILE" || true
# ldd on musl exits 0 even for unresolved deps and prints them; parse names.
for needed in $(ldd "$NODE_FILE" 2>/dev/null | awk '{print $1}' | grep -E '^lib'); do
  case "$needed" in
    # Stock musl / loader libs that are always present in any Alpine image.
    libc.musl-*.so.* | ld-musl-*.so.* | libc.so | libdl.so* | libm.so* | libpthread.so* | librt.so*)
      continue
      ;;
    # Already bundled.
    libpdfium.so)
      continue
      ;;
  esac
  src=$(find /usr/lib /usr/lib64 -maxdepth 3 -name "$needed" 2>/dev/null | head -n1)
  if [ -z "$src" ]; then
    echo "WARN: could not locate $needed under /usr/lib, skipping"
    continue
  fi
  src=$(readlink -f "$src")
  [ -f "$src" ] || { echo "ERROR: $src does not resolve to a file"; exit 1; }
  cp -v "$src" "./$needed"
done

echo "Bundled libs in $(pwd):"
ls -la *.so* *.node 2>/dev/null
