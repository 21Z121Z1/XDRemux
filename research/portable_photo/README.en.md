# Portable photo inference experiment

The probe generates person and sky class probabilities and monocular relative inverse depth from each photo on ONNX Runtime CPU. It writes an observation bundle with input, model, and output hashes. The optional MediaPipe Selfie Multiclass pass adds hair and skin confidence masks. Masks use display-upright coordinates. Depth retains floating-point samples on the model grid. A relative depth value cannot be used as calibrated disparity or recorded camera focus.

## Run the probe

Use Python 3.11 or newer with NumPy, Pillow, and ONNX Runtime. Download the pinned FP32 graphs into a local directory. The probe checks their SHA-256 hashes before inference. The depth graph comes from Depth Anything V2 Small, whose upstream card declares Apache 2.0. SegFormer's NVIDIA ADE20K checkpoint has model-specific terms in its upstream card. Review those terms for redistribution and product use. The experiment keeps both weights outside Git.

- [Depth Anything V2 Small upstream card](https://huggingface.co/depth-anything/Depth-Anything-V2-Small-hf) and [pinned ONNX graph](https://huggingface.co/onnx-community/depth-anything-v2-small/resolve/4472b7362082ad9968fee890ca0f1e5aca36b93d/onnx/model.onnx)
- [NVIDIA SegFormer upstream card](https://huggingface.co/nvidia/segformer-b0-finetuned-ade-512-512) and [pinned ONNX graph](https://huggingface.co/Xenova/segformer-b0-finetuned-ade-512-512/resolve/d3e5499fa8701ff0453ca940a8dfeae39b2f1504/onnx/model.onnx)

Save the graphs as `depth.onnx` and `segmentation.onnx`. From the repository root, run the following commands with paths appropriate for your machine.

```sh
python -m pip install numpy pillow onnxruntime
python -m research.portable_photo.probe \
  fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg \
  --models /path/to/models --output /tmp/samsung-observations
```

To try skin and hair, install `mediapipe`, save the [pinned Selfie Multiclass model](https://storage.googleapis.com/mediapipe-models/image_segmenter/selfie_multiclass_256x256/float32/1/selfie_multiclass_256x256.tflite) as `selfie_multiclass.tflite` in the same model directory, and pass `--human-attributes`. See the [MediaPipe task documentation](https://ai.google.dev/edge/mediapipe/solutions/vision/image_segmenter) for the model's labels. The probe adds the two skin class probabilities. The Linux Python package used here also needs the GLES runtime library at load time, including with CPU inference.

The optional `--person-model rvm` pass tests Robust Video Matting's MobileNetV3 FP32 alpha prediction with fresh recurrent state for each photo. Save its [v1.0.0 release graph](https://github.com/PeterL1n/RobustVideoMatting/releases/download/v1.0.0/rvm_mobilenetv3_fp32.onnx) as `person_rvm.onnx`. The default person and sky producer remains the tested SegFormer checkpoint. See the [RVM model, inference contract, and GPL-3.0 license](https://github.com/PeterL1n/RobustVideoMatting/tree/v1.0.0).

Use an RGB SDR preview of the full source photo. Pillow applies EXIF orientation and converts embedded ICC profiles to sRGB. The probe assumes sRGB for untagged previews.

## Write a semantic HEIF candidate

Build the Rust example and pass `--heif-writer` to run decode, inference, assembly, and decoded matte validation from one HDR HEIF. The writer decodes the same staged photo used for assembly to an upright sRGB raster. Each inferred L8 plane gets its own image item, Apple auxiliary type, and XMP descriptor. The writer reopens all of those items and verifies their pixels and the gain-map semantics before publication. The output manifest records the source and candidate hashes.

```sh
cargo build --locked -p xdremux-cli
cargo build --locked -p xdremux-runtime --example portable_photo_mattes
target/debug/xdremux convert \
  --input fixtures/proxdr/oppo/find-x7-ultra/lhdr-v2-02.heic \
  --output /tmp/oppo-hdr.heic
python -m research.portable_photo.probe /tmp/oppo-hdr.heic \
  --models /path/to/models --output /tmp/oppo-semantic-candidate \
  --heif-writer target/debug/examples/portable_photo_mattes --human-attributes
target/debug/xdremux validate /tmp/oppo-semantic-candidate/semantic-candidate.heic --semantic
```

The candidate carries semantic mattes and the original HDR resources. Complete Apple Portrait also needs disparity and focus metadata. Photographic Styles also needs the style property list, Linear Thumbnail, and Style Delta Map. The bundle keeps the float32 relative inverse depth as a separate observation.

## Linux observations

ONNX Runtime 1.32.0 CPU produced all three resources for each of these public fixtures. The foreground values below are the fraction of mask pixels at or above 128 of 255. They describe model output on a few photos.

| Fixture | Person | Sky | Relative inverse depth |
| --- | ---: | ---: | --- |
| Samsung `jpeg-ultrahdr-01.jpg` | 4.160% | 0% | 392 × 518, 0.147–7.435 |
| Xiaomi `android-v1-ultrahdr-01.jpg` | 0.193% | 20.457% | 518 × 392, 0–4.060 |
| OPPO `uhdr-portrait-01.heic` via JPEG preview | 20.369% | 0% | 392 × 518, 0–5.672 |

The OPPO Portrait photo shows a plush octopus, so the person response is a false detection. RVM marked 43.209% of that preview as person foreground. MediaPipe 1.2.3 also produced a small skin response on it (0.082% at 128). Use a human portrait with annotated regions to evaluate skin and hair quality. On the Samsung photo, SegFormer marked 4.160% as person and RVM marked 4.237%. On the Xiaomi photo with several distant people, the figures were 0.193% and 0.039% respectively.

The OPPO preview was generated with ImageMagick using the first image, `-auto-orient -colorspace sRGB -strip -resize '1536x1536>'`. This preview is suitable for an inference smoke test. HDR and Apple readback need independent verification using the original input.

The end-to-end HEIF command used the public OPPO `lhdr-v2-02.heic` fixture. The HDR output retained its validated gain-map semantics. The decoded person, sky, skin and hair mattes exactly matched their generated 694 × 1024 L8 rasters. The sky foreground fraction was 14.119%.

## Compare with Apple

On an arm64 macOS 27 host, give the comparator the observation bundle, the original RGB preview, and the compiled Apple adapter. The comparator checks the preview hash and asks Vision for the same roles represented in the bundle. It validates each packed L8 response and reports the Vision request class, revision and geometry alongside the scores.

```sh
python -m research.portable_photo.compare \
  /tmp/samsung-observations fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg \
  --apple-adapter /path/to/xdremux-apple-adapter
```

To score an existing full-frame upright Vision PNG, give the comparator the candidate PNG and the reference PNG as positional arguments.

The comparison reports mean absolute L8 error and IoU at 128. For the Samsung sample on macOS, SegFormer person scored 0.764 IoU and 3.90 mean absolute error (0–255). Both sky foregrounds were empty, giving undefined IoU and a mean absolute error of 0.006. The job preserved the native Vision grid dimensions. The ImageIO check tests whether the final HEIF exposes the auxiliary items. Comparing Portrait blur and Styles edits still requires Photos. Compare relative depth ordering before fitting calibration and preserve calibrated source depth where present.

## Product boundary

- **Portrait.** The existing pipeline takes producer disparity, focus, calibration, and optional subject and hair priors from OPPO Portrait. Keep those source facts. A single-photo depth model is a possible input for images without producer depth. That path still requires focus and calibration policy supported by evidence. Complete Portrait also needs person, skin, hair, teeth, and glasses mattes. SegFormer ADE20K supplies person and sky only. Selfie Multiclass adds skin and hair. An ATR-trained human parser such as SCHP is a candidate for sunglasses, with separate evaluation needed for clear glasses and checkpoint and training-data terms. Teeth need a dedicated mouth-region model and a review of false positives for closed mouths.
- **Photographic Styles.** The [research repository's generated auxiliary experiment](https://github.com/21Z121Z1/Photographic_Style_Research/blob/ce25aa3/docs/generated_aux_construction_plan.md) fits thumbnails from the source scene and documents a neutral Standard residual. Its [HDR graft study](https://github.com/21Z121Z1/Photographic_Style_Research/blob/ce25aa3/docs/preserve_base_hdr_style_graft_2026-06-01.md) distinguishes an HDR gain contribution from a style residual. The research command supplies the three Styles roles through per-photo inference and a Rust HEIF writer. Product integration still needs native checks on the exact descriptors and codec, scene classification, the Main10 Linear Thumbnail encoder, and the final editing contract. An inferred non-Standard StyleDeltaMap needs a validated scene-dependent model.
- **Texture Styles.** Instance masks, finer categories, and processor facts have their own contract. See the [Texture research](../texture_styles/README.en.md) for evidence on partial and aliased resources.
