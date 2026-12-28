#!/bin/sh
# Synthetic: 180 s at 2 fps, a keyframe every 60 s, luma 40 + frames since it.
ffmpeg -y -f lavfi -i "color=black:s=32x32:r=2:d=180,format=yuv420p,geq=lum='40+mod(N,120)':cb=128:cr=128" \
  -c:v libx264 -profile:v baseline -threads 1 -crf 10 -g 120 -keyint_min 120 -sc_threshold 0 \
  -x264-params "scenecut=0:aud=0:sliced-threads=0" -bsf:v 'filter_units=remove_types=6' \
  -f h264 "$(dirname "$0")/sparse.h264"
