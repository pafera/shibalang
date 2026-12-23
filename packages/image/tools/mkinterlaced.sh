#!/bin/sh
# Interlaced PNGs from the generated inputs: sh mkinterlaced.sh fixtures/inputs
set -e
D=$1
il() { magick "$D/$1" -strip -interlace PNG "$@" ; }
conv() { # src dst extra...
  src=$1; dst=$2; shift 2
  magick "$D/$src" -strip "$@" -interlace PNG "$D/$dst"
}
conv gray8_33x17.png il_gray8_33x17.png -define png:color-type=0 -define png:bit-depth=8
conv gray8_7x5.png il_gray8_7x5.png -define png:color-type=0 -define png:bit-depth=8
conv gray8_1x1.png il_gray8_1x1.png -define png:color-type=0 -define png:bit-depth=8
conv rgb8_33x17.png il_rgb8_33x17.png -define png:color-type=2 -define png:bit-depth=8
conv rgb8_7x5.png il_rgb8_7x5.png -define png:color-type=2 -define png:bit-depth=8
conv rgb8_1x1.png il_rgb8_1x1.png -define png:color-type=2 -define png:bit-depth=8
conv rgba8_33x17.png il_rgba8_33x17.png -define png:color-type=6 -define png:bit-depth=8
conv rgba8_7x5.png il_rgba8_7x5.png -define png:color-type=6 -define png:bit-depth=8
conv rgb16_33x17.png il_rgb16_33x17.png -define png:color-type=2 -define png:bit-depth=16
conv rgba16_7x5.png il_rgba16_7x5.png -define png:color-type=6 -define png:bit-depth=16
conv gray16_33x17.png il_gray16_33x17.png -define png:color-type=0 -define png:bit-depth=16
conv graya8_33x17.png il_graya8_33x17.png -define png:color-type=4 -define png:bit-depth=8
conv graya16_7x5.png il_graya16_7x5.png -define png:color-type=4 -define png:bit-depth=16
conv gray4_33x17.png il_gray4_33x17.png -define png:color-type=0 -define png:bit-depth=4
conv gray2_33x17.png il_gray2_33x17.png -define png:color-type=0 -define png:bit-depth=2
conv gray1_33x17.png il_gray1_33x17.png -define png:color-type=0 -define png:bit-depth=1
conv gray1_7x5.png il_gray1_7x5.png -define png:color-type=0 -define png:bit-depth=1
conv pal4_full_9x7.png il_pal4_9x7.png -define png:color-type=3 -define png:bit-depth=4
conv pal8_trns_full_9x7.png il_pal8_trns_9x7.png -define png:color-type=3 -define png:bit-depth=8
conv size_100x80_rgb8.png il_rgb8_100x80.png -define png:color-type=2 -define png:bit-depth=8
conv size_256x256_rgba8.png il_rgba8_256x256.png -define png:color-type=6 -define png:bit-depth=8
