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

Use an RGB SDR JPEG or PNG preview of the full source photo. Pillow applies EXIF orientation and converts embedded ICC profiles to sRGB. The probe assumes sRGB for untagged previews. For HEIF, export the primary image with a decoder that preserves its display geometry and correctly converts its colour to SDR sRGB. Keep the original HEIF for HDR, metadata, and depth analysis.

## Linux observations

ONNX Runtime 1.32.0 CPU produced all three resources for each of these public fixtures. The foreground values below are the fraction of mask pixels at or above 128 of 255. They describe model output on a few photos. The run has no annotation or Apple reference.

| Fixture | Person | Sky | Relative inverse depth |
| --- | ---: | ---: | --- |
| Samsung `jpeg-ultrahdr-01.jpg` | 4.160% | 0% | 392 × 518, 0.147–7.435 |
| Xiaomi `android-v1-ultrahdr-01.jpg` | 0.193% | 20.457% | 518 × 392, 0–4.060 |
| OPPO `uhdr-portrait-01.heic` via JPEG preview | 20.369% | 0% | 392 × 518, 0–5.672 |

MediaPipe 1.2.3 produced nonzero skin and hair confidence on the OPPO preview. Skin covered 0.082% above the 128 threshold, and hair never reached that threshold (maximum 32 of 255). This unlabelled example warrants a larger, aligned comparison before considering the model as a Vision replacement.

The OPPO preview was generated with ImageMagick using the first image, `-auto-orient -colorspace sRGB -strip -resize '1536x1536>'`. This preview is suitable for an inference smoke test. HDR and Apple readback need independent verification using the original input.

## Compare with Apple

On an arm64 macOS 27 host, give the comparator the observation bundle, the original RGB preview, and the compiled Apple adapter. The comparator checks the preview hash and asks Vision for the same roles represented in the bundle. It validates each packed L8 response and reports the Vision request class, revision and geometry alongside the scores.

```sh
python -m research.portable_photo.compare \
  /tmp/samsung-observations fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg \
  --apple-adapter /path/to/xdremux-apple-adapter
```

To score an existing full-frame upright Vision PNG, give the comparator the candidate PNG and the reference PNG as positional arguments.

The comparison reports soft absolute error and IoU at 128. Two empty foregrounds have undefined IoU. A promotion decision also needs edge accuracy around hair and gaps, small and multiple people, difficult skies, all orientation cases, and comparison of the rendered Portrait blur and Styles edits in Photos. Compare relative depth ordering before fitting any calibration, and keep calibrated-source depth as a separate baseline.

## Product boundary

- **Portrait.** The existing pipeline takes producer disparity, focus, calibration, and optional subject and hair priors from OPPO Portrait. Keep those source facts. A single-photo depth model is a possible input for images without producer depth. That path still requires focus and calibration policy supported by evidence. Complete Portrait also needs person, skin, hair, teeth, and glasses mattes. SegFormer ADE20K supplies person and sky only. Selfie Multiclass adds skin and hair. An ATR-trained human parser such as SCHP is a candidate for sunglasses, with separate evaluation needed for clear glasses and checkpoint and training-data terms. Teeth need a dedicated mouth-region model and a review of false positives for closed mouths.
- **Photographic Styles.** The [research repository's generated auxiliary experiment](https://github.com/21Z121Z1/Photographic_Style_Research/blob/ce25aa3/docs/generated_aux_construction_plan.md) fits thumbnails from the source scene and documents a neutral Standard residual. Its [HDR graft study](https://github.com/21Z121Z1/Photographic_Style_Research/blob/ce25aa3/docs/preserve_base_hdr_style_graft_2026-06-01.md) distinguishes an HDR gain contribution from a style residual. Keep XDRemux's existing Rust thumbnail and tone calculations and preserve HDR resources. The optional probe covers the three Styles roles. Their quality and geometry still need validation. The current ImageIO auxiliary scaffold and final native readback are additional Apple dependencies. A Rust HEIF writer needs exact descriptor, profile, encoding, and relationship validation against native outputs. An inferred non-Standard StyleDeltaMap still needs a validated scene-dependent model.
- **Texture Styles.** Instance masks, finer categories, and processor facts have their own contract. See the [Texture research](../texture_styles/README.en.md) for evidence on partial and aliased resources.
- **XDRemux-Flutter.** [BeetMan/XDRemux-Flutter](https://github.com/BeetMan/XDRemux-Flutter) ships a separate Rust core through [Dart FFI](https://github.com/BeetMan/XDRemux-Flutter/blob/f46174b9ee1380b5ea248c72124f00d37cb4936d/apps/flutter/lib/ffi/xdremux_ffi.dart) and includes a cross-platform x265 encoder. Its [Portrait pipeline](https://github.com/BeetMan/XDRemux-Flutter/blob/f46174b9ee1380b5ea248c72124f00d37cb4936d/docs/modules/portrait-pipeline.md) uses the producer depth and focus window, and documents mapping depth and masks to the storage frame. The [Styles pipeline](https://github.com/BeetMan/XDRemux-Flutter/blob/f46174b9ee1380b5ea248c72124f00d37cb4936d/docs/modules/styles-pipeline.md) fits per-photo style data and writes a portable HEIF graph. Its Styles 3 writer also adds twelve black category placeholders, with a Huawei person-contour exception. The [Styles 2 writer](https://github.com/BeetMan/XDRemux-Flutter/blob/f46174b9ee1380b5ea248c72124f00d37cb4936d/xdremux/rust/src/styles_native.rs) accepts a raw sky matte during experiments. Study its item properties, descriptor and reference construction as a possible replacement for the ImageIO scaffold. Feed validated per-photo planes through a typed Rust interface. Placeholder masks and environment-variable file overrides serve different purposes from that interface. XDRemux's existing Rust graph validation and Apple readback remain the acceptance criteria.
