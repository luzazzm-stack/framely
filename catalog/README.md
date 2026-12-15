# Framely model catalog

Files: `catalog.json` (shape in `../docs/SPEC.md`), `workflows/*.json` (ComfyUI API format), `validate.py`.

Check it: `python catalog/validate.py` (offline). `python catalog/validate.py --check-urls` also sends an HTTP HEAD to every file URL.

Facts checked on 14 Dec 2026. File names, sizes and sha256 come from the Hugging Face tree API. Node classes were checked in ComfyUI 0.48.0 (commit 893424f) and city96/ComfyUI-GGUF main.

## Models in v1

| id | variants | notes |
|---|---|---|
| wan22-ti2v-5b | fp16 | t2v + i2v, 18.1 GB |
| wan22-a14b-t2v / wan22-a14b-i2v | fp8 + Lightning, GGUF Q8_0 / Q5_K_M / Q4_K_M + Lightning | high-noise + low-noise experts, 4-step LoRA from Comfy-Org/Wan-2.2. 28.7 to 40.3 GB |
| ltxv-098-2b-distilled | one | no audio, 11.5 GB |
| ltx23-22b-distilled | fp8 | audio, cuda only, 39.0 GB |
| hunyuan-video-15-t2v / -i2v | 720p and 480p | separate models because t2v and i2v use different checkpoints. 20.7 to 29.0 GB |
| minimax-h3 | w6a8 pruned + 8-step turbo LoRA | audio, cuda only, 37.0 GB |

The A14B models are split into t2v and i2v because each uses different expert files. The workflow file names are baked into each template, so there is one workflow per variant.

## Later (not in v1)

- LTX-2.5: native ComfyUI support exists, but the weights are gated on Hugging Face (Lightricks/LTX-2.5). The app cannot download gated files without a login and licence click. Add it when Framely supports a Hugging Face token. LTX-2.3 is shipped instead.
- Kandinsky 6.0 Lite: needs the custom nodes `kandinsky6` and `kandinsky6-sr` (the repo README says so), plus a Diffusers-style folder layout with JSON configs. The native ComfyUI file `comfy_extras/nodes_kandinsky5.py` is for Kandinsky 5, not 6. It is outside "native nodes or ComfyUI-GGUF".
- LTX-2.3 / LTX-2.5 two-stage (spatial upscaler) and IC-LoRA recipes, HunyuanVideo 1.5 super-resolution, MiniMax H3 reference-to-video, FastH3: not needed for the basic t2v / i2v flow.
- Wan 2.2 A14B fp16/bf16 and other precisions: files exist in Comfy-Org/Wan-2.2 but are 57 GB or more.

## Things to know

- MiniMax H3 needs ComfyUI 0.38.0 or newer for the w6a8 build. Its licence limits commercial use of outputs in the US, EU, UK and Korea (paid licence). HunyuanVideo 1.5 is not usable in the EU, UK or South Korea. The `license` field says so.
- GGUF workflows use `UnetLoaderGGUF`, so the app must keep the ComfyUI-GGUF node installed. It reads `diffusion_models/`, so GGUF files go there.
- The Wan 2.2 A14B workflows take `{{STEPS}}` as the total and split it in half (high-noise expert first). With the Lightning LoRA, use 4 steps and cfg 1.
- LTX-2.3 workflows use the distilled fixed 8-step sigma schedule, so they have no `{{STEPS}}`. The validator allows this only when a `ManualSigmas` node is present. LTX-2.3 needs both `{{WIDTH}}` and `{{HEIGHT}}` to be multiples of 32, and `{{FRAMES}}` of the form 8n+1.
- `SaveVideo` always uses `format: mp4` with codec `h264`.
- `est_seconds_5s_720p_16gb` comes from vram16.ullu-egg.com (RTX 5080 16 GB, 64 GB RAM, 10 Dec 2026). It is set only where the measured setup matches the variant: Wan 5B (234 s), Wan A14B fp8 (226 s, 4-step LoRA), LTX-Video (23 s, 1216x704), LTX-2.3 (45 s). It is null elsewhere. For HunyuanVideo 1.5 the page measured 24 min for 720p with the 480p model, which matches none of our variants. That page lists MiniMax H3 only as FastH3, a different checkpoint.
- VRAM and RAM numbers are conservative estimates, not measurements. They come from the benchmark page's peak VRAM and system RAM figures, the modelfit.io verdicts, ComfyUI docs and model file sizes. `min` assumes ComfyUI offloading to system RAM. Check them with real runs on target GPUs.

## Node classes used and where they are defined

ComfyUI paths are under `comfy_extras/` unless noted. The full list with files is in `NODE_ALLOWLIST` in `validate.py`.

- `nodes.py`: CLIPLoader, CLIPTextEncode, CLIPVisionEncode, CLIPVisionLoader, CheckpointLoaderSimple, DualCLIPLoader, ImageScale, KSampler, KSamplerAdvanced, LoadImage, LoraLoaderModelOnly, UNETLoader, VAEDecode, VAELoader
- `nodes_video.py`: CreateVideo, SaveVideo
- `nodes_custom_sampler.py`: BasicGuider, BasicScheduler, CFGGuider, KSamplerSelect, ManualSigmas, RandomNoise, SamplerCustom, SamplerCustomAdvanced
- `nodes_wan.py`: Wan22ImageToVideoLatent, WanImageToVideo
- `nodes_hunyuan.py`: EmptyHunyuanLatentVideo, EmptyHunyuanVideo15Latent, HunyuanVideo15ImageToVideo
- `nodes_lt.py`: EmptyLTXVLatentVideo, LTXVConcatAVLatent, LTXVConditioning, LTXVImgToVideo, LTXVImgToVideoInplace, LTXVPreprocess, LTXVScheduler, LTXVSeparateAVLatent
- `nodes_lt_audio.py`: LTXAVTextEncoderLoader, LTXVAudioVAEDecode, LTXVAudioVAELoader, LTXVEmptyLatentAudio
- `nodes_minimax_h3.py`: MiniMaxH3ImageToVideo
- `nodes_model_advanced.py`: ModelSamplingSD3
- `nodes_math.py`: ComfyMathExpression
- `nodes_primitive.py`: PrimitiveInt
- `nodes_audio.py`: VAEDecodeAudio
- ComfyUI-GGUF `nodes.py`: UnetLoaderGGUF

## How the workflows were tested

Every workflow was run through ComfyUI 0.48.0's own `validate_prompt` (CPU build, zero-byte stand-in model files, placeholders filled with sample values). All 20 pass: node names, input names, combo values and links are correct. `SaveVideo` with `format: mp4` and `format.codec: h264` was also run for real on a tiny image and produced an H.264 MP4. No model weights were downloaded and no GPU run was done, so image quality and VRAM numbers are untested.

Placeholder keys used: `{{PROMPT}}`, `{{NEG_PROMPT}}`, `{{WIDTH}}`, `{{HEIGHT}}`, `{{FRAMES}}`, `{{FPS}}`, `{{STEPS}}`, `{{SEED}}`, `{{IMAGE}}`, `{{OUT_PREFIX}}`. The app should replace each whole JSON string, numbers become numbers. `{{OUT_PREFIX}}` is the `filename_prefix` of `SaveVideo`.
