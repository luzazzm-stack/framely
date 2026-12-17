<div align="center">

<img src="docs/images/logo.svg" width="96" alt="Framely logo">

# Framely

**Make AI videos on your own PC.**<br>
Type what you want to see, or drop in a photo, and Framely turns it into a video.<br>
It runs on your own graphics card. No account, no subscription, nothing uploaded.

<br>

<a href="https://github.com/luzazzm-stack/framely/releases/latest/download/Framely-Setup.exe"><img src="docs/images/download-button.svg" width="340" alt="Download Framely for Windows"></a>

<sub>Beta · version 0.1.1 · <a href="https://github.com/luzazzm-stack/framely/releases/latest">What's new</a></sub>

<br><br>

<img src="docs/images/models.png" width="860" alt="Framely shows which video models fit your PC">

</div>

<br>

## Get started in 4 steps

**1. Download.** Click the orange button above. You get one small file, `Framely-Setup.exe`.

**2. Open the file.** Windows will probably show a blue box that says *"Windows protected your PC"*. That's normal for new apps from small makers.
Click **More info**, then **Run anyway**.

> If your browser says the file "isn't commonly downloaded", click the **⋯** or the arrow next to it and pick **Keep**.

**3. Let Framely set itself up.** The first time it opens, Framely gets everything it needs by itself. You don't install Python or anything else.
This takes about **10 to 20 minutes** depending on your internet. Keep the window open.
If Windows asks for permission to install "Microsoft Visual C++", click **Yes**.

**4. Pick a model and make a video.** Framely checks your graphics card and shows which models will run well on it. Click **Install** on one, wait for it to download, then go to **Create**, type what you want, and press **Generate**.

<br>

## What it looks like

<table>
<tr>
<td width="50%"><img src="docs/images/setup.png" alt="First-time setup screen"><br><sub><b>Setup</b> · gets everything ready for you, once</sub></td>
<td width="50%"><img src="docs/images/models.png" alt="Models screen"><br><sub><b>Models</b> · shows what runs well on your PC</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/create.png" alt="Create a video screen"><br><sub><b>Create</b> · type an idea, press Generate</sub></td>
<td width="50%"><img src="docs/images/gallery.png" alt="Gallery screen"><br><sub><b>Gallery</b> · every video you've made</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/downloads.png" alt="Downloads screen"><br><sub><b>Downloads</b> · model downloads and what's installed</sub></td>
<td width="50%"><img src="docs/images/settings.png" alt="Settings screen"><br><sub><b>Settings</b> · folders and which graphics cards to use</sub></td>
</tr>
</table>

<br>

## Will it run on my PC?

| | You need | Better |
|---|---|---|
| **System** | Windows 10 or 11, 64-bit | |
| **Graphics card** | NVIDIA with **8 GB** video memory | NVIDIA with **12 GB or more** |
| **Memory (RAM)** | 16 GB | 32 GB or more |
| **Free disk space** | 30 GB | 100 GB or more, on a fast SSD |
| **Internet** | Needed for setup and for downloading models | |

You don't need to work this out yourself. Framely checks your PC and marks every model **Runs well**, **Runs slowly** or **Won't fit**.

Not enough RAM for a big model (but at least 16 GB), and your models folder is on an SSD? Framely can still run it in **low-memory mode**: it reads the model from the SSD instead of RAM. It is much slower and uses most of your PC's memory and disk while it runs, so close other heavy apps first.

<details>
<summary><b>AMD, Intel and laptop graphics</b></summary>
<br>

- **NVIDIA RTX cards** are the main target.
- **AMD Radeon RX 7600 or newer, and RX 9000 series** are supported, but they are newer and less tested.
- **Intel Arc** (A-series and B-series) is supported, but less tested.
- **Built-in laptop graphics** (Intel UHD/Iris, AMD Radeon Vega) are too weak for video models. Framely tells you so instead of failing later.
- **Two graphics cards?** Framely can use both and make two videos at once.

</details>

<br>

## Video models you can use

All of them are free, open models. Framely downloads them for you.

| Model | Good at | Sound | Download | Needs at least |
|---|---|:---:|---:|---|
| **LTX-Video 0.9.8 2B** | The fastest. Great for trying ideas. | | 11 GB | 8 GB video memory |
| **Wan 2.2 TI2V 5B** | Text or photo to video, good all-rounder | | 18 GB | 8 GB video memory |
| **Wan 2.2 A14B** (text or photo) | Best motion quality here | | 29 GB | 8 GB video memory, 32 GB RAM |
| **HunyuanVideo 1.5** (text or photo) | Follows motion in your prompt closely | | 21 GB | 12 GB video memory |
| **LTX-2.3 22B** | Video **with sound**: speech, effects, music | ✓ | 39 GB | 16 GB video memory |
| **MiniMax H3** | Video **with sound**, top quality | ✓ | 37 GB | 16 GB video memory |

Each model has its own licence. You can see it on its card in Framely. A few limit business use or some countries.

<br>

## Questions

<details>
<summary><b>Is it really free? Do I need an account?</b></summary>
<br>
Yes, it's free. There's no account and no sign-up. Framely runs open models on your own graphics card, so there's nothing to pay for.
</details>

<details>
<summary><b>Where do my videos go?</b></summary>
<br>
They're saved in your <b>Videos\Framely</b> folder. You can also see them all in the <b>Gallery</b> tab.
</details>

<details>
<summary><b>Where are the models saved? They're big.</b></summary>
<br>
Framely picks the SSD with the most free space (if it has at least 100 GB free), otherwise the drive with the most free space, and makes a <b>Framely\models</b> folder there. You can choose a different folder during setup or later in <b>Settings</b>.
</details>

<details>
<summary><b>Is anything sent to the internet?</b></summary>
<br>
Only downloads: the video engine during setup, and the models you choose. Your prompts, photos and videos stay on your PC.
</details>

<details>
<summary><b>Making a video is slow. Is that normal?</b></summary>
<br>
Yes. A 5-second video takes from about 30 seconds to several minutes, depending on the model and your card. For quick tries, use <b>LTX-Video 0.9.8 2B</b>. Close games and other heavy apps while Framely is working.
</details>

<details>
<summary><b>Something went wrong. What do I do?</b></summary>
<br>

1. Close Framely and open it again. Setup continues from where it stopped.
2. If your graphics card is NVIDIA, update its driver from <a href="https://www.nvidia.com/Download/index.aspx">nvidia.com</a> (version 570 or newer).
3. Still stuck? <a href="https://github.com/luzazzm-stack/framely/issues/new/choose">Tell us here</a>. It helps a lot if you attach the log files from this folder (paste the path into the File Explorer address bar):
   <code>%LOCALAPPDATA%\Framely\logs</code>

</details>

<details>
<summary><b>How do I uninstall it?</b></summary>
<br>
Open <b>Settings → Apps → Installed apps</b>, find <b>Framely</b>, and click <b>Uninstall</b>. Your videos and downloaded models are not deleted. To free that space, delete the <b>Framely\models</b> folder yourself.
</details>

<br>

## For developers

<details>
<summary>How Framely is built</summary>
<br>

- **App:** [Tauri 2](https://tauri.app) (Rust) with a React + TypeScript UI in `ui/`.
- **Engine:** on first run the app downloads a private copy of Python (via [uv](https://github.com/astral-sh/uv)), PyTorch for the detected GPU, [ComfyUI](https://github.com/Comfy-Org/ComfyUI), [ComfyUI-GGUF](https://github.com/city96/ComfyUI-GGUF) and ffmpeg into `%LOCALAPPDATA%\Framely`. Nothing is installed system-wide.
- **Models:** `catalog/catalog.json` lists models, file sizes and hardware needs. The app also reads it from this repo, so new models can be added without a new release. Workflows are in `catalog/workflows/`.
- **Full design:** [`docs/SPEC.md`](docs/SPEC.md).

Build it yourself (needs Node 20+, Rust and the Tauri prerequisites):

```bash
cd ui && npm install && cd ..
cd src-tauri && cargo test && ../ui/node_modules/.bin/tauri build
```

The installer ends up in `src-tauri/target/release/bundle/nsis/`.

</details>

<br>

<div align="center">
<sub>MIT licence · Framely is not affiliated with the makers of the models it runs.</sub>
</div>
