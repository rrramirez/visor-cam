#!/usr/bin/env bash
# Builds a minimal FFmpeg for packaging Visor on macOS: shared libraries with
# only the codecs, formats and filters Visor uses, and the codec libraries
# (x264, libvpx, opus, SVT-AV1) linked in statically. The result replaces
# Homebrew's full FFmpeg (and its ~90 dependencies) in Visor.app.
#
# The codec libraries are built here too: Homebrew's are made for the macOS of
# the Mac they're installed on, and Visor also runs on older ones.
#
#   scripts/build-ffmpeg-macos.sh      # installs into target/ffmpeg-min/prefix
#
# Requires Homebrew `cmake pkgconf` and the Xcode command line tools.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
version="7.1.2"
work="$root/target/ffmpeg-min"
src="$work/ffmpeg-$version"
prefix="$work/prefix"
jobs="$(sysctl -n hw.ncpu)"

# Everything is built for the oldest macOS Visor runs on. The compiler and
# linker read this one, also through the libraries' own build scripts.
MACOSX_DEPLOYMENT_TARGET="$(sed -n '/LSMinimumSystemVersion/{n;s/.*<string>\(.*\)<\/string>.*/\1/p;}' "$root/packaging/macos/Info.plist")"
[ -n "$MACOSX_DEPLOYMENT_TARGET" ] || { echo "error: no LSMinimumSystemVersion in Info.plist" >&2; exit 1; }
export MACOSX_DEPLOYMENT_TARGET
# What it doesn't have is an error, so that configure scripts, which try
# functions out, don't settle on it.
newer="-Werror=unguarded-availability-new"

# Rebuilt whenever this script (the configuration) or the oldest macOS changes.
stamp="$prefix/.built-by"
script_hash="$(shasum -a 256 "$0" | cut -d' ' -f1) $MACOSX_DEPLOYMENT_TARGET"
if [ -f "$prefix/lib/pkgconfig/libavcodec.pc" ] && [ "$(cat "$stamp" 2>/dev/null)" = "$script_hash" ] &&
    [ "${1:-}" != "--force" ]; then
    echo "Minimal FFmpeg already built in $prefix (pass --force to rebuild)"
    exit 0
fi

mkdir -p "$work"

# fetch <name> <url> <sha256>: unpacks the archive into $work/<name>, afresh.
fetch() {
    local archive="$work/$1.archive"
    if ! echo "$3  $archive" | shasum -a 256 -c - >/dev/null 2>&1; then
        echo "==> Downloading $1"
        curl -sSfL "$2" -o "$archive"
        echo "$3  $archive" | shasum -a 256 -c - >/dev/null ||
            { echo "error: $2 isn't the file it was" >&2; exit 1; }
    fi
    rm -rf "${work:?}/$1"
    mkdir -p "$work/$1"
    tar -xf "$archive" -C "$work/$1" --strip-components 1
}

codecs="$work/codecs"
rm -rf "$codecs"

# x264 has no release archives; a commit's hash vouches for what's in it.
x264_commit="31e19f92f00c7003fa115047ce50978bc98c3a0d"
echo "==> Building x264"
rm -rf "$work/x264"
git init -q "$work/x264"
git -C "$work/x264" fetch -q --depth 1 https://code.videolan.org/videolan/x264.git "$x264_commit"
git -C "$work/x264" checkout -q FETCH_HEAD
(
    cd "$work/x264"
    ./configure --prefix="$codecs" --enable-static --enable-pic --disable-cli \
        --disable-lsmash --disable-swscale --disable-ffms --extra-cflags="$newer"
    make -j"$jobs"
    make install
)

echo "==> Building libvpx"
fetch libvpx "https://github.com/webmproject/libvpx/archive/refs/tags/v1.15.2.tar.gz" \
    26fcd3db88045dee380e581862a6ef106f49b74b6396ee95c2993a260b4636aa
(
    cd "$work/libvpx"
    # Named, as it takes a macOS newer than itself for an unknown system, and
    # then builds without the processor's fast paths. darwin23 is macOS 14.
    ./configure --prefix="$codecs" --target=arm64-darwin23-gcc \
        --enable-static --disable-shared --enable-pic --enable-vp9-highbitdepth \
        --enable-runtime-cpu-detect --disable-examples --disable-tools \
        --disable-docs --disable-unit-tests --extra-cflags="$newer"
    make -j"$jobs"
    make install
)

echo "==> Building opus"
fetch opus "https://ftp.osuosl.org/pub/xiph/releases/opus/opus-1.5.2.tar.gz" \
    65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1
(
    cd "$work/opus"
    ./configure --prefix="$codecs" --enable-static --disable-shared --with-pic \
        --disable-doc --disable-extra-programs CFLAGS="-O2 $newer"
    make -j"$jobs"
    make install
)

echo "==> Building SVT-AV1"
fetch svt-av1 "https://gitlab.com/AOMediaCodec/SVT-AV1/-/archive/v3.1.0/SVT-AV1-v3.1.0.tar.bz2" \
    8231b63ea6c50bae46a019908786ebfa2696e5743487270538f3c25fddfa215a
cmake -S "$work/svt-av1" -B "$work/svt-av1/visor-build" \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$codecs" -DCMAKE_INSTALL_LIBDIR=lib \
    -DCMAKE_C_FLAGS="$newer" -DBUILD_SHARED_LIBS=OFF -DBUILD_APPS=OFF -DBUILD_TESTING=OFF -DSVT_AV1_LTO=OFF
cmake --build "$work/svt-av1/visor-build" -j "$jobs"
cmake --install "$work/svt-av1/visor-build"

fetch "ffmpeg-$version" "https://ffmpeg.org/releases/ffmpeg-$version.tar.xz" \
    089bc60fb59d6aecc5d994ff530fd0dcb3ee39aa55867849a2bbc4e555f9c304

echo "==> Configuring FFmpeg"
cd "$src"
PKG_CONFIG_PATH="$codecs/lib/pkgconfig" PKG_CONFIG_LIBDIR="$codecs/lib/pkgconfig" ./configure \
    --pkg-config-flags=--static \
    --prefix="$prefix" \
    --enable-shared --disable-static \
    --enable-gpl --enable-version3 \
    --disable-programs --disable-doc --disable-debug --disable-postproc \
    --disable-network --disable-autodetect --disable-everything \
    --enable-pthreads --enable-videotoolbox --enable-audiotoolbox --enable-avfoundation \
    --enable-libx264 --enable-libvpx --enable-libopus --enable-libsvtav1 \
    --enable-protocol=file \
    --enable-indev=avfoundation \
    --enable-demuxer=mov,matroska,gif,aac \
    --enable-muxer=mp4,ipod,mov,webm,matroska,gif \
    --enable-decoder=h264,hevc,aac,mp3float,alac,pcm_s16le,pcm_s16be,pcm_s24le,pcm_f32le,rawvideo,vp8,vp9,opus,gif \
    --enable-encoder=libx264,h264_videotoolbox,aac,libvpx_vp9,libsvtav1,libopus,gif,mjpeg \
    --enable-parser=h264,hevc,aac,mpegaudio,vp8,vp9,opus,av1 \
    --enable-hwaccel=h264_videotoolbox \
    --enable-bsfs \
    --enable-filter=buffer,buffersink,abuffer,abuffersink,format,aformat,scale,aresample,atempo,highpass,afftdn,loudnorm,null,anull,palettegen,paletteuse,split \
    --enable-swscale --enable-swresample \
    --extra-cflags="$newer" \
    --extra-ldflags="-Wl,-headerpad_max_install_names" \
    --install-name-dir='@rpath'

echo "==> Building FFmpeg"
make -j"$jobs"
rm -rf "$prefix"
make install
echo "$script_hash" >"$stamp"

echo "==> Done"
du -sh "$prefix/lib"/*.dylib | sort -h | tail -8
