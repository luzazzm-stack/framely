#!/usr/bin/env python3
"""Framely catalog validator (stdlib only).

Usage:
  python catalog/validate.py                 offline checks, prints OK or the errors
  python catalog/validate.py --check-urls    also sends an HTTP HEAD to every file URL (needs internet)

Checks: catalog JSON shape (see docs/SPEC.md, Model catalog), workflow files exist and parse, only allowed
placeholders, every node class_type is in NODE_ALLOWLIST, no duplicate ids, links point to real nodes,
every model file a workflow loads is listed in the variant's files.
"""
import json
import os
import re
import sys
import urllib.error
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))

ALLOWED_PLACEHOLDERS = {"PROMPT", "NEG_PROMPT", "WIDTH", "HEIGHT", "FRAMES", "FPS", "STEPS", "SEED", "IMAGE", "OUT_PREFIX"}
REQUIRED_PLACEHOLDERS = {"PROMPT", "WIDTH", "HEIGHT", "FRAMES", "FPS", "STEPS", "SEED", "OUT_PREFIX"}
MODES = {"t2v", "i2v"}
BACKENDS = {"cuda", "rocm", "xpu"}
DEST_DIRS = {"diffusion_models", "checkpoints", "text_encoders", "vae", "loras", "clip_vision", "latent_upscale_models"}

# class_type -> file where its definition was found (ComfyUI 0.48.0 source, commit 893424f, 14 Dec 2026,
# github.com/Comfy-Org/ComfyUI; UnetLoaderGGUF from github.com/city96/ComfyUI-GGUF main).
# To add a node: find it in the ComfyUI source first, then add it here with its file.
NODE_ALLOWLIST = {
    "BasicGuider": "comfy_extras/nodes_custom_sampler.py",
    "BasicScheduler": "comfy_extras/nodes_custom_sampler.py",
    "CFGGuider": "comfy_extras/nodes_custom_sampler.py",
    "CLIPLoader": "nodes.py",
    "CLIPTextEncode": "nodes.py",
    "CLIPVisionEncode": "nodes.py",
    "CLIPVisionLoader": "nodes.py",
    "CheckpointLoaderSimple": "nodes.py",
    "ComfyMathExpression": "comfy_extras/nodes_math.py",
    "CreateVideo": "comfy_extras/nodes_video.py",
    "DualCLIPLoader": "nodes.py",
    "EmptyHunyuanLatentVideo": "comfy_extras/nodes_hunyuan.py",
    "EmptyHunyuanVideo15Latent": "comfy_extras/nodes_hunyuan.py",
    "EmptyLTXVLatentVideo": "comfy_extras/nodes_lt.py",
    "HunyuanVideo15ImageToVideo": "comfy_extras/nodes_hunyuan.py",
    "ImageScale": "nodes.py",
    "KSampler": "nodes.py",
    "KSamplerAdvanced": "nodes.py",
    "KSamplerSelect": "comfy_extras/nodes_custom_sampler.py",
    "LTXAVTextEncoderLoader": "comfy_extras/nodes_lt_audio.py",
    "LTXVAudioVAEDecode": "comfy_extras/nodes_lt_audio.py",
    "LTXVAudioVAELoader": "comfy_extras/nodes_lt_audio.py",
    "LTXVConcatAVLatent": "comfy_extras/nodes_lt.py",
    "LTXVConditioning": "comfy_extras/nodes_lt.py",
    "LTXVEmptyLatentAudio": "comfy_extras/nodes_lt_audio.py",
    "LTXVImgToVideo": "comfy_extras/nodes_lt.py",
    "LTXVImgToVideoInplace": "comfy_extras/nodes_lt.py",
    "LTXVPreprocess": "comfy_extras/nodes_lt.py",
    "LTXVScheduler": "comfy_extras/nodes_lt.py",
    "LTXVSeparateAVLatent": "comfy_extras/nodes_lt.py",
    "LoadImage": "nodes.py",
    "LoraLoaderModelOnly": "nodes.py",
    "ManualSigmas": "comfy_extras/nodes_custom_sampler.py",
    "MiniMaxH3ImageToVideo": "comfy_extras/nodes_minimax_h3.py",
    "ModelSamplingSD3": "comfy_extras/nodes_model_advanced.py",
    "PrimitiveInt": "comfy_extras/nodes_primitive.py",
    "RandomNoise": "comfy_extras/nodes_custom_sampler.py",
    "SamplerCustom": "comfy_extras/nodes_custom_sampler.py",
    "SamplerCustomAdvanced": "comfy_extras/nodes_custom_sampler.py",
    "SaveVideo": "comfy_extras/nodes_video.py",
    "UNETLoader": "nodes.py",
    "UnetLoaderGGUF": "ComfyUI-GGUF/nodes.py",
    "VAEDecode": "nodes.py",
    "VAEDecodeAudio": "comfy_extras/nodes_audio.py",
    "VAELoader": "nodes.py",
    "Wan22ImageToVideoLatent": "comfy_extras/nodes_wan.py",
    "WanImageToVideo": "comfy_extras/nodes_wan.py",
}

# node class -> input names that hold a model file name (must be one of the variant's files)
LOADER_INPUTS = {
    "UNETLoader": ["unet_name"],
    "UnetLoaderGGUF": ["unet_name"],
    "CLIPLoader": ["clip_name"],
    "DualCLIPLoader": ["clip_name1", "clip_name2"],
    "VAELoader": ["vae_name"],
    "CheckpointLoaderSimple": ["ckpt_name"],
    "LoraLoaderModelOnly": ["lora_name"],
    "CLIPVisionLoader": ["clip_name"],
    "LTXAVTextEncoderLoader": ["text_encoder", "ckpt_name"],
    "LTXVAudioVAELoader": ["ckpt_name"],
}

PH_RE = re.compile(r"\{\{(.*?)\}\}")
SHA_RE = re.compile(r"^[0-9a-f]{64}$")

errors = []


def err(msg):
    errors.append(msg)


def pairs_no_dups(path):
    def hook(pairs):
        seen = set()
        for k, _ in pairs:
            if k in seen:
                err(f"{path}: duplicate key {k!r}")
            seen.add(k)
        return dict(pairs)
    return hook


def load_json(path):
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f, object_pairs_hook=pairs_no_dups(os.path.relpath(path, HERE)))
    except FileNotFoundError:
        err(f"missing file {os.path.relpath(path, HERE)}")
    except json.JSONDecodeError as e:
        err(f"{os.path.relpath(path, HERE)}: invalid JSON: {e}")
    return None


def is_num(x):
    return isinstance(x, (int, float)) and not isinstance(x, bool)


def check_workflow(rel, mode, variant_files, where):
    path = os.path.join(HERE, rel)
    wf = load_json(path)
    if wf is None:
        return
    if not isinstance(wf, dict) or not wf:
        err(f"{where}: {rel} must be a non-empty object of node id -> node")
        return
    used_ph = set()
    saw_save = False
    file_names = {os.path.basename(d) for d in variant_files}
    for nid, node in wf.items():
        w = f"{where}: {rel} node {nid}"
        if not isinstance(node, dict) or set(node) - {"class_type", "inputs", "_meta"} or "class_type" not in node or "inputs" not in node:
            err(f"{w}: must be {{class_type, inputs}}")
            continue
        ct, inputs = node["class_type"], node["inputs"]
        if ct not in NODE_ALLOWLIST:
            err(f"{w}: class_type {ct!r} is not in NODE_ALLOWLIST")
        if ct == "SaveVideo":
            saw_save = True
            if inputs.get("format") != "mp4":
                err(f"{w}: SaveVideo must save mp4 (format == 'mp4')")
        if not isinstance(inputs, dict):
            err(f"{w}: inputs must be an object")
            continue
        for k, v in inputs.items():
            if isinstance(v, list):
                if len(v) != 2 or not isinstance(v[0], str) or not isinstance(v[1], int) or v[1] < 0:
                    err(f"{w}: input {k!r} link must be [node_id, slot]")
                elif v[0] not in wf:
                    err(f"{w}: input {k!r} links to missing node {v[0]!r}")
                elif v[0] == nid:
                    err(f"{w}: input {k!r} links to itself")
            elif isinstance(v, str):
                for m in PH_RE.finditer(v):
                    if v != m.group(0):
                        err(f"{w}: input {k!r}: placeholder must be the whole string, got {v!r}")
                    elif m.group(1) not in ALLOWED_PLACEHOLDERS:
                        err(f"{w}: input {k!r}: unknown placeholder {{{{{m.group(1)}}}}}")
                    else:
                        used_ph.add(m.group(1))
            elif isinstance(v, (dict, type(None))):
                err(f"{w}: input {k!r} has unsupported value type")
        if ct in LOADER_INPUTS:
            for k in LOADER_INPUTS[ct]:
                v = inputs.get(k)
                if isinstance(v, str) and v not in file_names:
                    err(f"{w}: loads {v!r} which is not in this variant's files")
    if not saw_save:
        err(f"{where}: {rel} has no SaveVideo node")
    fixed_schedule = any(isinstance(n, dict) and n.get("class_type") == "ManualSigmas" for n in wf.values())
    for p in REQUIRED_PLACEHOLDERS - used_ph:
        if p == "STEPS" and fixed_schedule:
            continue  # distilled recipe with a fixed sigma list: step count is baked into the schedule
        err(f"{where}: {rel} never uses {{{{{p}}}}}")
    if mode == "i2v" and "IMAGE" not in used_ph:
        err(f"{where}: {rel} is i2v but never uses {{{{IMAGE}}}}")
    if mode == "t2v" and "IMAGE" in used_ph:
        err(f"{where}: {rel} is t2v but uses {{{{IMAGE}}}}")
    # cycle check
    state = {}

    def visit(n):
        if state.get(n) == 1:
            return True
        if state.get(n) == 2:
            return False
        state[n] = 1
        for v in (wf[n].get("inputs") or {}).values():
            if isinstance(v, list) and len(v) == 2 and v[0] in wf and visit(v[0]):
                return True
        state[n] = 2
        return False
    for n in wf:
        if isinstance(wf[n], dict) and visit(n):
            err(f"{where}: {rel} has a cycle")
            break


def validate():
    cat = load_json(os.path.join(HERE, "catalog.json"))
    if cat is None:
        return None
    if not isinstance(cat, dict) or cat.get("version") != 1 or not isinstance(cat.get("models"), list) or not cat["models"]:
        err("catalog.json: need {version: 1, models: [non-empty]}")
        return None
    seen_models = set()
    referenced = set()
    dests = {}
    all_files = []
    for mi, m in enumerate(cat["models"]):
        mid = m.get("id") if isinstance(m, dict) else None
        w = f"model[{mi}] {mid}"
        if not isinstance(m, dict):
            err(f"{w}: must be an object")
            continue
        if not isinstance(mid, str) or not re.fullmatch(r"[a-z0-9][a-z0-9-]*", mid):
            err(f"{w}: id must be lowercase letters, digits, dashes")
        if mid in seen_models:
            err(f"{w}: duplicate model id")
        seen_models.add(mid)
        for k in ("name", "maker", "license", "description"):
            if not isinstance(m.get(k), str) or not m[k].strip():
                err(f"{w}: {k} must be a non-empty string")
        modes = m.get("modes")
        if not isinstance(modes, list) or not modes or not set(modes) <= MODES or len(set(modes)) != len(modes):
            err(f"{w}: modes must be a non-empty unique subset of {sorted(MODES)}")
            modes = []
        if not isinstance(m.get("audio"), bool):
            err(f"{w}: audio must be a boolean")
        be = m.get("backends")
        if not isinstance(be, list) or not be or not set(be) <= BACKENDS:
            err(f"{w}: backends must be a non-empty subset of {sorted(BACKENDS)}")
        variants = m.get("variants")
        if not isinstance(variants, list) or not variants:
            err(f"{w}: variants must be a non-empty list")
            continue
        seen_v = set()
        for vi, v in enumerate(variants):
            vid = v.get("id") if isinstance(v, dict) else None
            vw = f"{w} variant[{vi}] {vid}"
            if not isinstance(v, dict):
                err(f"{vw}: must be an object")
                continue
            if not isinstance(vid, str) or not re.fullmatch(r"[a-z0-9][a-z0-9-]*", vid):
                err(f"{vw}: id must be lowercase letters, digits, dashes")
            if vid in seen_v:
                err(f"{vw}: duplicate variant id in model")
            seen_v.add(vid)
            if not isinstance(v.get("label"), str) or not v["label"].strip():
                err(f"{vw}: label must be a non-empty string")
            for k in ("min_vram_gb", "rec_vram_gb", "min_ram_gb", "rec_ram_gb"):
                if not is_num(v.get(k)) or v[k] <= 0:
                    err(f"{vw}: {k} must be a positive number")
            if all(is_num(v.get(k)) for k in ("min_vram_gb", "rec_vram_gb")) and v["min_vram_gb"] > v["rec_vram_gb"]:
                err(f"{vw}: min_vram_gb > rec_vram_gb")
            if all(is_num(v.get(k)) for k in ("min_ram_gb", "rec_ram_gb")) and v["min_ram_gb"] > v["rec_ram_gb"]:
                err(f"{vw}: min_ram_gb > rec_ram_gb")
            est = v.get("est_seconds_5s_720p_16gb")
            if est is not None and (not is_num(est) or est <= 0):
                err(f"{vw}: est_seconds_5s_720p_16gb must be null or a positive number")
            d = v.get("defaults")
            if not isinstance(d, dict) or not all(isinstance(d.get(k), int) and not isinstance(d.get(k), bool) and d[k] > 0
                                                  for k in ("width", "height", "frames", "fps", "steps")):
                err(f"{vw}: defaults needs positive ints width, height, frames, fps, steps")
            files = v.get("files")
            dest_list = []
            if not isinstance(files, list) or not files:
                err(f"{vw}: files must be a non-empty list")
                files = []
            for fi, f in enumerate(files):
                fw = f"{vw} file[{fi}]"
                if not isinstance(f, dict):
                    err(f"{fw}: must be an object")
                    continue
                url, dest, size, sha = f.get("url"), f.get("dest"), f.get("size"), f.get("sha256")
                if not isinstance(url, str) or not re.fullmatch(r"https://huggingface\.co/[\w.-]+/[\w.-]+/resolve/main/\S+", url):
                    err(f"{fw}: url must be an https://huggingface.co/<org>/<repo>/resolve/main/... link")
                if not isinstance(dest, str) or "\\" in dest or dest.startswith("/") or ".." in dest.split("/") or dest.count("/") != 1 \
                        or dest.split("/")[0] not in DEST_DIRS:
                    err(f"{fw}: dest must be '<{'|'.join(sorted(DEST_DIRS))}>/<file>', got {dest!r}")
                elif isinstance(url, str) and os.path.basename(url) != os.path.basename(dest):
                    err(f"{fw}: dest file name differs from url file name")
                if not isinstance(size, int) or isinstance(size, bool) or size <= 0:
                    err(f"{fw}: size must be a positive integer (bytes)")
                if not isinstance(sha, str) or not SHA_RE.match(sha):
                    err(f"{fw}: sha256 must be 64 lowercase hex chars")
                if isinstance(dest, str):
                    dest_list.append(dest)
                    prev = dests.get(dest)
                    if prev and prev != (url, size, sha):
                        err(f"{fw}: dest {dest} used elsewhere with different url/size/sha256")
                    dests[dest] = (url, size, sha)
                all_files.append((f"{vw} {dest}", url))
            if len(set(dest_list)) != len(dest_list):
                err(f"{vw}: duplicate dest inside variant")
            wfm = v.get("workflow")
            if not isinstance(wfm, dict) or not wfm:
                err(f"{vw}: workflow must map mode -> workflow path")
                continue
            if set(wfm) != set(modes):
                err(f"{vw}: workflow modes {sorted(wfm)} must equal model modes {sorted(modes)}")
            for mode, rel in wfm.items():
                if mode not in MODES or not isinstance(rel, str) or not re.fullmatch(r"workflows/[\w.-]+\.json", rel):
                    err(f"{vw}: bad workflow entry {mode!r}: {rel!r}")
                    continue
                referenced.add(rel)
                check_workflow(rel, mode, dest_list, vw)
    wf_dir = os.path.join(HERE, "workflows")
    if os.path.isdir(wf_dir):
        for fn in sorted(os.listdir(wf_dir)):
            if fn.endswith(".json") and "workflows/" + fn not in referenced:
                err(f"workflows/{fn} is not referenced by catalog.json")
    else:
        err("missing workflows/ folder")
    return cat, all_files


def check_urls(all_files):
    urls = {}
    for label, url in all_files:
        if isinstance(url, str):
            urls.setdefault(url, label)
    ok = bad = 0
    for url, label in urls.items():
        req = urllib.request.Request(url, method="HEAD", headers={"User-Agent": "framely-catalog-validate"})

        class NoRedirect(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *a, **k):
                return None
        opener = urllib.request.build_opener(NoRedirect)
        try:
            code = opener.open(req, timeout=30).status
        except urllib.error.HTTPError as e:
            code = e.code
        except Exception as e:  # network problem
            code = f"ERR {e}"
        if code in (200, 302):
            ok += 1
        else:
            bad += 1
            err(f"HEAD {url} -> {code} ({label})")
    print(f"URL check: {len(urls)} unique file URLs, {ok} returned 200/302, {bad} failed")


def main():
    res = validate()
    if "--check-urls" in sys.argv and res:
        check_urls(res[1])
    if errors:
        print(f"FAILED with {len(errors)} error(s):")
        for e in errors:
            print("  -", e)
        sys.exit(1)
    cat = res[0]
    nv = sum(len(m["variants"]) for m in cat["models"])
    nw = len({r for m in cat["models"] for v in m["variants"] for r in v["workflow"].values()})
    print(f"OK: {len(cat['models'])} models, {nv} variants, {nw} workflows, 0 errors")


if __name__ == "__main__":
    main()
