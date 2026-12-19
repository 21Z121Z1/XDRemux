# Portable photo observations

English | [简体中文](README.md)

This opt-in research probe runs CPU inference on each RGB SDR preview. It records person and sky class probabilities and relative inverse depth. Optional models add hair and skin probabilities or raw scene classification logits. Outputs are an observation bundle of PNG, NumPy and JSON files.

Use a preview covering the full photo. Pillow applies EXIF orientation and converts embedded ICC profiles to sRGB. The probe assumes sRGB for untagged previews. Probability images use the upright display grid with a top-left origin. The inverse-depth array keeps its own model grid and float32 samples. An observation bundle is complete when it contains `observations.json` with the preview, checkpoint and output SHA-256 digests. Choose a new output directory under an existing parent directory.

## Run the probe

Use Python 3.11 or newer with NumPy, Pillow and ONNX Runtime. Store the selected checkpoint files in a local directory. The probe verifies each checkpoint before loading it. Review the upstream terms before selecting a model, and keep model files outside Git.

| Save as | Model |
| --- | --- |
| `depth.onnx` | [Depth Anything V2 Small model card](https://huggingface.co/depth-anything/Depth-Anything-V2-Small-hf) and [pinned ONNX graph](https://huggingface.co/onnx-community/depth-anything-v2-small/resolve/4472b7362082ad9968fee890ca0f1e5aca36b93d/onnx/model.onnx) |
| `segmentation.onnx` | [SegFormer ADE20K model card](https://huggingface.co/nvidia/segformer-b0-finetuned-ade-512-512) and [pinned ONNX graph](https://huggingface.co/Xenova/segformer-b0-finetuned-ade-512-512/resolve/d3e5499fa8701ff0453ca940a8dfeae39b2f1504/onnx/model.onnx) |

Run from the repository root.

```sh
python -m pip install numpy pillow onnxruntime
python -m research.portable_photo.probe \
  fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg \
  --models /path/to/models --output /path/to/samsung-observations
```

Select `--person-model pphumanseg` with the [pinned PP-HumanSeg graph](https://media.githubusercontent.com/media/opencv/opencv_zoo/48b10fa505aeb51fbd127fc60a5c660040e823b7/models/human_segmentation_pphumanseg/human_segmentation_pphumanseg_2023mar.onnx) saved as `person-pphumanseg.onnx`. Select `--sky-model u2net` with the [pinned U²-Net export](https://huggingface.co/JianyuanWang/skyseg/resolve/3ba8c6df1d9ba9ff26f637c7ba9568ac11a9aa7f/skyseg.onnx) saved as `sky-u2net.onnx`. With both selected, the probe uses those two graphs for person and sky.

Install `mediapipe` and select `--human-attributes` for hair and skin. Save the [pinned Selfie Multiclass model](https://storage.googleapis.com/mediapipe-models/image_segmenter/selfie_multiclass_256x256/float32/1/selfie_multiclass_256x256.tflite) as `selfie_multiclass.tflite`. MediaPipe on Linux may require system GLES libraries at load time.

Install `tokenizers` and select `--scene-classifier` to record SigLIP logits for food, sunset, indoor and outdoor prompts. Save the [pinned graph](https://huggingface.co/onnx-community/siglip-base-patch16-224-ONNX/resolve/9f0328bdd0eb4f62d0f6c10625f43d882b32102b/onnx/model_int8.onnx) as `siglip.onnx` and the [pinned tokenizer](https://huggingface.co/Xenova/siglip-base-patch16-224/resolve/4649052661e53c7000355844105f8a1792088239/tokenizer.json) as `siglip-tokenizer.json`. Treat the scores as observations of these prompts. Scene calibration requires paired observations.

## Compare aligned masks

Use masks covering the same photo and framing. The comparison resizes the reference to the candidate grid and reports foreground overlap at L8 value 128 and mean absolute L8 error.

```sh
python -m research.portable_photo.compare candidate/sky.png reference/sky.png
```

Relative inverse depth describes estimated depth order. Metric disparity and capture focus require independent calibration or recorded capture values. Complete Portrait and Photographic Styles outputs require the native product resources, editing state and applicable consumer checks. Photos editing requires device evidence. [Apple features](../../docs/apple-features.en.md)
