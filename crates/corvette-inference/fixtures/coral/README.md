# Offline CPU detector fixtures

- `mobilenet.tflite` is a **modified** [Coral SSD MobileNet v1 COCO quantized no-NMS model](https://github.com/google-coral/test_data/blob/104342d2d3480b3e66203073dac24f4e2dbb4c41/ssd_mobilenet_v1_coco_quant_no_nms.tflite).
  `export.py` checks the upstream SHA-256, keeps the trained convolutions
  and exposes six pairs of box and class predictors instead of running
  postprocessing. It leaves the constant anchor buffer in place. The
  [90-slot label table](https://github.com/google-coral/test_data/blob/104342d2d3480b3e66203073dac24f4e2dbb4c41/coco_labels.txt)
  is unchanged, including the unused `n/a` slots. See [Apache 2.0](LICENSE).
- `hopper.rgb` is the [U.S. Navy portrait of Grace Hopper via TensorFlow](https://github.com/tensorflow/tensorflow/blob/v2.19.0/tensorflow/examples/label_image/data/grace_hopper.jpg),
  converted with Pillow 13.0.0 using
  `Image.open(path).convert('RGB').resize((300, 300), Image.Resampling.BICUBIC).tobytes()`.
  SHA-256 of the raw RGB: `894aaed460b32cd2524849ea7006f3225d8f3738a980b4383b2813bf8c6426c5`.

To reproduce the model in a scratch directory, use the Python packages pinned
in the [exporter](export.py) and run `python /path/to/export.py /path/to/ssd_mobilenet_v1_coco_quant_no_nms.tflite`.
Expected SHA-256: `138a58d0bf37fa48f86669c0978f8b60fdd465942bbd17faf9ff750f75a1c432`.
The original graph and the modified graph are **not** interchangeable.
See [reference procedure](../../../../README.md#raw-ssd-outputs) for the
original graph. The Rust tests need neither Python nor a download.

### Loopback RTSP fixture

The [H.264 slice](../../../corvette-storage/tests/support/hopper.idr.b64)
contains only the public `hopper.rgb` portrait above, offset on a black frame.
To reproduce from this directory (fixture generation only):

```sh
ffmpeg -f rawvideo -pix_fmt rgb24 -s 300x300 -framerate 2 -i hopper.rgb \
  -vf 'format=yuv420p,pad=640:400:324:50:black' -frames:v 1 -c:v libx264 \
  -profile:v baseline -threads 1 -qp 18 -f h264 photo.h264
```

Split on Annex B start codes, omit the SEI and base64-encode each remaining
NAL without its start code or line breaks. Use the SPS and PPS in the test's
`sprop-parameter-sets` and the IDR in `hopper.idr.b64`. Encoder versions may
differ; keep the three NALs together. No FFmpeg dependency at test time.

### Offline phase benchmark

`hopper.i420` is the same public portrait, converted once to tightly packed
limited-range BT.601 Y, U, V (300×300, 4:2:0). The CLI embeds these exact bytes;
it accepts neither image paths nor runtime conversion flags. Reproduce using
FFmpeg 8.1.1 in a scratch directory containing `hopper.rgb`:

```sh
ffmpeg -f rawvideo -pix_fmt rgb24 -s 300x300 -i hopper.rgb -pix_fmt yuv420p -frames:v 1 -f rawvideo hopper.i420
```

SHA-256: `dde915e038419108e4b7fd508239d5e9e8b604383c9462a6f6534369d4ee7dd7`.
