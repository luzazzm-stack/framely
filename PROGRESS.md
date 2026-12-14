PROGRESS: spec written, helpers starting Mon Dec 14 22:22:49 NST 2026
[ui] Mon Dec 14 22:25:28 ui/ scaffolding, installing npm packages
[ui] Mon Dec 14 22:31:47 all screens + api/mock written, running tsc/build
[ui] Mon Dec 14 22:36:15 ui done: build passes, screenshots in ui/shots, dev server killed
[backend] src-tauri scaffold written: Cargo.toml, tauri.conf.json (devUrl 127.0.0.1:1420), capabilities (core:default + dialog:default), icons from assets/logo.svg.
[backend] modules written (compile check pending): util, settings, hardware, net (Range resume), catalog (fit), downloads, engine (steps 1-8), runner (Job Object), jobs, gallery, commands.
[backend] Notes for UI: GalleryItem.created = unix seconds; thumb_path = "" when none; Gpu.driver = "" when unknown; extra event engine-state state "stopped"; extra fields cancelled/message/step on error events.
[catalog] Mon Dec 14 22:45 research done: HF files/sha256 gathered, node classes checked in ComfyUI 0.48.0 source. LTX-2.5 gated, Kandinsky 6 needs custom nodes -> later. Writing workflows + validate.py now.
[backend] cargo check OK, cargo test 43 passed. Real build needs catalog/ files to exist (resource glob ../catalog/**); until then use TAURI_CONFIG='{"bundle":{"resources":[]}}'.
[backend] DONE: cargo check OK (real config, resources glob changed to ../catalog/**/* because trailing ** matches only dirs), cargo test 44 passed, 0 failed.
[catalog] Tue Dec 15 00:14 DONE: catalog.json (8 models, 16 variants), 20 workflows, validate.py OK, 41/41 URLs HEAD 200/302, workflows pass ComfyUI 0.48.0 validate_prompt. LTX-2.5 (gated) and Kandinsky 6 (custom nodes) listed as later in catalog/README.md.
