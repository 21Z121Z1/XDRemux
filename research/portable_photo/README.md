# 便携照片观测

[English](README.en.md) | 简体中文

这个显式运行的研究工具对每张 RGB SDR 预览进行 CPU 推理，并记录人物与天空类别概率和相对逆深度。可选模型提供头发与皮肤概率，或记录原始场景分类 logits。结果为包含 PNG、NumPy 和 JSON 文件的观测包。

使用覆盖整张照片的预览。Pillow 应用 EXIF 方向，并按嵌入的 ICC 配置转换到 sRGB。工具将未标记的预览视为 sRGB。概率图使用以左上角为原点的正向显示网格。逆深度数组保留自身模型网格及 float32 样本。完整观测包包含 `observations.json`，其中记录预览、模型文件和各输出的 SHA-256。请在已存在的父目录下选择一个新的输出目录。

## 运行工具

使用 Python 3.11 或更高版本，以及 NumPy、Pillow 和 ONNX Runtime。将所选模型文件放入本地目录。工具在加载前验证每个模型文件。选择模型前请查阅上游条款，并在 Git 之外保存模型文件。

| 保存文件名 | 模型 |
| --- | --- |
| `depth.onnx` | [Depth Anything V2 Small 模型卡](https://huggingface.co/depth-anything/Depth-Anything-V2-Small-hf)和[固定版本的 ONNX 图](https://huggingface.co/onnx-community/depth-anything-v2-small/resolve/4472b7362082ad9968fee890ca0f1e5aca36b93d/onnx/model.onnx) |
| `segmentation.onnx` | [SegFormer ADE20K 模型卡](https://huggingface.co/nvidia/segformer-b0-finetuned-ade-512-512)和[固定版本的 ONNX 图](https://huggingface.co/Xenova/segformer-b0-finetuned-ade-512-512/resolve/d3e5499fa8701ff0453ca940a8dfeae39b2f1504/onnx/model.onnx) |

在仓库根目录运行。

```sh
python -m pip install numpy pillow onnxruntime
python -m research.portable_photo.probe \
  fixtures/motion-photo/samsung/jpeg-ultrahdr-01.jpg \
  --models /path/to/models --output /path/to/samsung-observations
```

使用 `--person-model pphumanseg` 时，将[固定版本的 PP-HumanSeg 图](https://media.githubusercontent.com/media/opencv/opencv_zoo/48b10fa505aeb51fbd127fc60a5c660040e823b7/models/human_segmentation_pphumanseg/human_segmentation_pphumanseg_2023mar.onnx)保存为 `person-pphumanseg.onnx`。使用 `--sky-model u2net` 时，将[固定版本的 U²-Net 导出](https://huggingface.co/JianyuanWang/skyseg/resolve/3ba8c6df1d9ba9ff26f637c7ba9568ac11a9aa7f/skyseg.onnx)保存为 `sky-u2net.onnx`。同时选用这两个选项时，人物和天空分别使用这两个模型。

安装 `mediapipe` 并使用 `--human-attributes` 可生成头发和皮肤概率。将[固定版本的 Selfie Multiclass 模型](https://storage.googleapis.com/mediapipe-models/image_segmenter/selfie_multiclass_256x256/float32/1/selfie_multiclass_256x256.tflite)保存为 `selfie_multiclass.tflite`。Linux 上的 MediaPipe 加载时可能需要系统 GLES 库。

安装 `tokenizers` 并使用 `--scene-classifier` 可记录食物、日落、室内和户外提示词的 SigLIP logits。将[固定版本的模型](https://huggingface.co/onnx-community/siglip-base-patch16-224-ONNX/resolve/9f0328bdd0eb4f62d0f6c10625f43d882b32102b/onnx/model_int8.onnx)保存为 `siglip.onnx`，将[固定版本的分词器](https://huggingface.co/Xenova/siglip-base-patch16-224/resolve/4649052661e53c7000355844105f8a1792088239/tokenizer.json)保存为 `siglip-tokenizer.json`。这些分数是对所用提示词的观测。场景标定需要配对观测。

## 比较对齐的蒙版

使用覆盖同一照片和取景范围的蒙版。比较工具将参考蒙版调整到候选网格，在 L8 值 128 处计算前景重叠，并报告 L8 平均绝对误差。

```sh
python -m research.portable_photo.compare candidate/sky.png reference/sky.png
```

相对逆深度描述估计的深度顺序。度量视差和拍摄焦点需要独立标定或使用相机记录值。完整的人像和摄影风格输出需要原生产品资源、编辑状态和相应的消费者检查。Photos 编辑需要实机证据。[Apple 功能](../../docs/apple-features.md)
