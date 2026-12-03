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

Use `--person-model pphumanseg` with the [pinned Apache-2.0 OpenCV Zoo graph](https://media.githubusercontent.com/media/opencv/opencv_zoo/48b10fa505aeb51fbd127fc60a5c660040e823b7/models/human_segmentation_pphumanseg/human_segmentation_pphumanseg_2023mar.onnx) as `person-pphumanseg.onnx` to compare PP-HumanSeg. It marked 4.398% of the Samsung photo and 35.149% of the plush-octopus preview as person foreground. Keep its weights outside the repository. [OpenCV Zoo model card](https://github.com/opencv/opencv_zoo/tree/48b10fa505aeb51fbd127fc60a5c660040e823b7/models/human_segmentation_pphumanseg)

Use `--sky-model u2net` with the [pinned MIT-licensed U²-Net export](https://huggingface.co/JianyuanWang/skyseg/resolve/3ba8c6df1d9ba9ff26f637c7ba9568ac11a9aa7f/skyseg.onnx) as `sky-u2net.onnx`. The probe keeps the graph's foreground probabilities. On the Xiaomi photo, it marked 18.904% of pixels as sky with 0.858 IoU against SegFormer. Both produced no sky foreground on the indoor Samsung control. Selecting both alternate providers uses only their checkpoints for person and sky. [Upstream U²-Net sky project](https://github.com/xiongzhu666/Sky-Segmentation-and-Post-processing)

To evaluate scene classification, install `tokenizers` and use `--scene-classifier`. Save the [pinned SigLIP int8 graph](https://huggingface.co/onnx-community/siglip-base-patch16-224-ONNX/resolve/9f0328bdd0eb4f62d0f6c10625f43d882b32102b/onnx/model_int8.onnx) and [pinned tokenizer](https://huggingface.co/Xenova/siglip-base-patch16-224/resolve/4649052661e53c7000355844105f8a1792088239/tokenizer.json) as `siglip.onnx` and `siglip-tokenizer.json`. The manifest records logits for food, sunset, indoor and outdoor prompts. The highest logits matched the known indoor Samsung and outdoor Xiaomi scenes. Their sigmoid scores were below 0.0001, outside the range of the current Vision cutoffs. Scene confidence calibration requires paired observations.

The optional `--eyeglasses` experiment uses a BlazeFace [short-range detector](https://storage.googleapis.com/mediapipe-models/face_detector/blaze_face_short_range/float16/1/blaze_face_short_range.tflite) as `face-detector.tflite` and the [pinned face parsing model](https://huggingface.co/jonathandinu/face-parsing/resolve/a99b26503a09c8cc0de4aad7057d39ac9224979e/onnx/model_quantized.onnx) as `face-parsing.onnx`. It projects each face crop's eyeglasses probabilities into the photo's display grid. The parser's terms limit it to non-commercial research and education. [Parser terms](https://huggingface.co/jonathandinu/face-parsing/blob/a99b26503a09c8cc0de4aad7057d39ac9224979e/README.md)

Use `--teeth` with the [pinned EasyPortrait face parsing export](https://huggingface.co/sadzip/EasyPortrait-ONNX/resolve/19e22b9d1bfd87e67b82e4b2749405686aeecba2/segformer_b0_fp_1024.onnx) as `face-teeth.onnx`. It predicts a dedicated teeth class across the photo. The export describes Apache-2.0 terms. Review the upstream EasyPortrait terms before redistributing the model. [Upstream project and terms](https://github.com/hukenovs/easyportrait#license)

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

The candidate carries semantic mattes and the original HDR resources. Complete Apple Portrait also needs disparity and focus metadata. The bundle keeps the float32 relative inverse depth as a separate observation.

## Generate a Standard Styles candidate

Use `--styles-candidate` with the same HDR HEIF command. The option enables the MediaPipe and SigLIP models. It also needs `ffmpeg` and `ffprobe` on PATH with libx265 Main 10 support.

```sh
python -m research.portable_photo.probe /tmp/oppo-hdr.heic \
  --models /path/to/models --output /tmp/oppo-styles-candidate \
  --heif-writer target/debug/examples/portable_photo_mattes --styles-candidate
target/debug/xdremux validate /tmp/oppo-styles-candidate/styles-candidate.heic --semantic
```

For a supported base-space HDR gain map, Rust reconstructs the scene at its component precision in linear light. It computes the property list and Apple Log Linear Thumbnail with the shared Standard Styles policy. The experiment uses softmax across four SigLIP prompts as provisional scene scores. FFmpeg converts the RGB16 codes to limited-range 10-bit YCbCr and x265 encodes the thumbnail. The decoder must reproduce the YCbCr samples exactly. The writer attaches the thumbnail, properties, and the existing neutral Standard Style Delta Map. It verifies the compressed primary and Gain Map, their HDR semantics, and the written property list and thumbnail before publication.

Linux produced valid candidates for OPPO `lhdr-v2-01.heic` and `lhdr-v2-02.heic`, with different property list and thumbnail hashes. The respective thumbnails were 1024 × 878 and 694 × 1024. The manifest contains the hashes, provisional scene scores, and software codec facts. The native check also passes the written property list to the Apple framework for key-1 readback. Photos editing requires device evidence.

The Windows research job runs both HEIF candidate commands on the same public OPPO fixtures with the package's portable HEVC dependencies and software Main 10 encoder. It keeps the JSON observations and checks both final HEIFs with the Rust CLI.

## Linux observations

ONNX Runtime 1.32.0 CPU produced all three resources for each of these public fixtures. The foreground values below are the fraction of mask pixels at or above 128 of 255. They describe model output on a few photos.

| Fixture | Person | Sky | Relative inverse depth |
| --- | ---: | ---: | --- |
| Samsung `jpeg-ultrahdr-01.jpg` | 4.160% | 0% | 392 × 518, 0.147–7.435 |
| Xiaomi `android-v1-ultrahdr-01.jpg` | 0.193% | 20.457% | 518 × 392, 0–4.060 |
| OPPO `uhdr-portrait-01.heic` via JPEG preview | 20.369% | 0% | 392 × 518, 0–5.672 |

The OPPO Portrait photo shows a plush octopus, so the person response is a false detection. RVM marked 43.209% of that preview as person foreground. MediaPipe 1.2.3 also produced a small skin response on it (0.082% at 128). Use a human portrait with annotated regions to evaluate skin and hair quality. On the Samsung photo, SegFormer marked 4.160% as person and RVM marked 4.237%. On the Xiaomi photo with several distant people, the figures were 0.193% and 0.039% respectively.

EasyPortrait marked 135 pixels at 128 or higher in the smiling astronaut's mouth on the pinned 512 × 512 photo. The closed-mouth and plush-octopus controls had no teeth pixels at that threshold. These checks cover a visible smile and two negative cases. [Public portrait fixture](https://github.com/scikit-image/scikit-image/blob/e8a42ba85aaf5fd9322ef9ca51bc21063b22fcae/skimage/data/astronaut.png)

The OPPO preview was generated with ImageMagick using the first image, `-auto-orient -colorspace sRGB -strip -resize '1536x1536>'`. This preview is suitable for an inference smoke test. HDR and Apple readback need independent verification using the original input.

The end-to-end HEIF command used the public OPPO `lhdr-v2-02.heic` fixture. The HDR output retained its validated gain-map semantics. The decoded person, sky, skin and hair mattes exactly matched their generated 694 × 1024 L8 rasters. The sky foreground fraction was 14.119%.

## Compare with recorded OPPO disparity

The comparison infers depth on the upright, unblurred OPPO JPEG and maps the result back to coded coordinates to align it with recorded disparity. It uses XDRemux's existing rank-to-disparity and focus calculations as the reference. The report also records the selected focus disparity and the digest of the generated focus XMP. A positive Spearman coefficient measures depth ordering. The affine fit uses alternating 64-pixel blocks on the same photo and reports the error on the other blocks.

```sh
python -m research.portable_photo.compare_depth \
  fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic \
  --heif-writer target/debug/examples/portable_photo_mattes \
  --depth-model /path/to/models/depth.onnx
```

| Public OPPO Portrait fixture | Spearman | Fitted slope | Held-out MAE as fraction of disparity span |
| --- | ---: | ---: | ---: |
| `uhdr-portrait-01.heic` | 0.950 | 0.216 | 6.55% |
| `uhdr-portrait-02.heic` | 0.976 | 0.142 | 5.37% |

The per-photo fits use the recorded disparity to compute scale and offset. A source without producer calibration requires independent evidence before exporting disparity or focus from the model.

To measure whether metric depth can help, pass both Portrait fixtures and add `--metric-depth-model /path/to/depth-metric-indoor.onnx`. Save the [pinned indoor metric graph](https://huggingface.co/k-okada/depth-anything-v2-metric-small-onnx/resolve/5494458701c7274fa82af484e2f2d226c948b54d/depth_anything_v2_metric_hypersim_vits_518.onnx) under that name. The inverse-meter output had rank correlations of 0.950 and 0.929. Fitting its scale and offset on one photo gave transfer errors of 12.74% and 13.04% of the other photo's observed disparity range. Those results support keeping captured disparity and focus for both samples. [Metric model owner](https://huggingface.co/depth-anything/Depth-Anything-V2-Metric-Hypersim-Small)

## Generate a Portable OPPO Portrait candidate

On a supported OPPO Portrait input, the experiment uses the original, unblurred JPEG and its accompanying gain JPEG. Rust reads the capture EXIF, projects the recorded ranks to disparity, and derives the focus region, camera calibration, aperture and rendering parameters. The HDR carrier preserves the storage-to-display rotation. The command also runs person, sky, hair, skin and teeth inference on that unblurred carrier. Eyeglasses remain opt-in.

```sh
python -m research.portable_photo.probe \
  fixtures/proxdr/oppo/find-x9-ultra/uhdr-portrait-01.heic \
  --models /path/to/models --output /tmp/oppo-portrait-candidate \
  --heif-writer target/debug/examples/portable_photo_mattes --portrait-candidate
target/debug/xdremux validate /tmp/oppo-portrait-candidate/portrait-candidate.heic --semantic
```

The writer stores L8 disparity under the HEIF depth auxiliary type. It records the per-photo Float16 bounds in both the HEVC depth representation and the XMP descriptor, alongside the calibration. It verifies the compressed primary, HDR gain resources and exact decoded L8 plane. For the two public OPPO Portrait samples, the maximum absolute quantization errors were 0.000582 and 0.000417 in the recorded disparity units.

On the first fixture, ImageIO recognized the portable disparity, focus region, HDR gain map and five supplied mattes. AVFoundation returned the same 1020 × 766 disparity grid and the same intrinsic matrix as XDRemux's native OPPO export. The disparity mean absolute difference was 0.000663 and its maximum was 0.051514. The comparison also measures both outputs against the recorded source disparity.

## Compare with Apple

On an arm64 macOS 27 host, give the comparator the observation bundle, the original RGB preview, and the compiled Apple adapter. The comparator checks the preview hash and asks Vision for the same roles represented in the bundle. It validates each packed L8 response and reports the Vision request class, revision and geometry alongside the scores.

```sh
python -m research.portable_photo.compare \
  /tmp/samsung-observations fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg \
  --apple-adapter /path/to/xdremux-apple-adapter
```

To score an existing full-frame upright Vision PNG, give the comparator the candidate PNG and the reference PNG as positional arguments.

The comparison reports mean absolute L8 error and IoU at 128. For the Samsung sample on macOS, SegFormer person scored 0.764 IoU and RVM scored 0.861. Both sky foregrounds were empty. The Xiaomi sky IoU was 0.887 and its mean absolute L8 error was 8.89. Vision detected no person foreground at 128 on the Xiaomi sample. The ImageIO check recognized the HDR gain map and all four matte types on the semantic candidate. The comparison reports the native grid dimensions so resampling is visible in the evidence.

On the public astronaut portrait, the hair, skin and teeth IoUs were 0.945, 0.838 and 0.716. ImageIO recognized the gain map and all five supplied matte types on the Standard Styles candidate, and the Apple Styles parser returned its exact 51,840-byte key-1 data. With `--scene-classifier`, the same-photo report includes SigLIP logits and Vision classifications from the upright preview.

## Product boundary

- **Portrait.** The OPPO experiment preserves producer disparity, focus and calibration through the new assembly. Matching the full product also requires evaluating producer matte priors, teeth and clear-glasses quality, and Photos blur. A distributable glasses producer and single-photo depth scale and focus remain open.
- **Photographic Styles.** The generated auxiliary study explains the source-scene thumbnail and neutral Standard residual. The HDR graft study explains the distinct roles of gain and Style Delta. Product use still requires a comparison of scene scores and thumbnail color against native output, the MakerNote and Texture editing state, and Photos editing tests. Other styles need evidence for generating their scene-dependent residuals. [Generated auxiliaries](https://github.com/21Z121Z1/Photographic_Style_Research/blob/ce25aa3/docs/generated_aux_construction_plan.md) · [HDR graft study](https://github.com/21Z121Z1/Photographic_Style_Research/blob/ce25aa3/docs/preserve_base_hdr_style_graft_2026-06-01.md)
- **Texture Styles.** Instance masks, finer categories, and processor facts have their own contract. See the [Texture research](../texture_styles/README.en.md) for evidence on partial and aliased resources.
