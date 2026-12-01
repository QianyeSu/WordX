# WordX Promo & Demo Media Pipeline

Reproducible, zero-npm pipeline generating `docs/assets/wordx-promo.mp4` (`1920×1080`, 30 fps H.264 + AAC) and `docs/assets/wordx-demo.gif` (`1280×720`, 20 fps lossless-RGB direct 256-color palette with `diff_mode=rectangle`) using local Google Chrome CDP, Node.js `v26+`, Python 3 stdlib, and `ffmpeg`.

## Files

- `scene.html`: Deterministic `1920×1080` motion-graphics canvas driven by `window.renderAt(t)` (`t ∈ [0.0, 26.0]`).
- `gen_audio.py`: Pure Python stdlib 48 kHz stereo ambient-tech synth (`Dm9 → BbMaj7 → C6 → Am7`, `-16 LUFS`).
- `render.mjs`: Headless Chrome CDP controller piping lossless RGB PNG frames directly to `ffmpeg` (`--stills` dumps 5 keyframe PNGs; `--gif-only` regenerates the 720p GIF directly).
- `gen_why_wordx.py`: Drives `vectorcraft-cli` headless to generate the 2×2 `docs/assets/why-wordx.svg` and `docs/assets/why-wordx-dark.svg` cards shown in `README.md`.

## Scene Timing

| Act | Time Range | Still Keyframe | Focus |
| :--- | :--- | :--- | :--- |
| Act 1 | `0.0–4.0 s` | `2.0 s` | Kinetic `WORDX` logo reveal & key specs |
| Act 2 | `4.0–10.0 s` | `7.5 s` | Legacy Python/OpenXML script vs `wordx` CLI (`−54.0%` output tokens) |
| Act 3 | `10.0–17.0 s` | `13.5 s` | Bilingual EN/ZH word-level redline + OMML/Zotero/Comment/Word guards |
| Act 4 | `17.0–22.5 s` | `20.0 s` | Controlled 4-task benchmark dashboard (`d87f81f`, `61/61` checks) |
| Act 5 | `22.5–26.0 s` | `24.5 s` | `wordx mcp` outro & repository URL |

## Reproduce (External Scratch Disk)

```sh
export TMPDIR=/path/to/external-scratch/tmp
export PYTHONDONTWRITEBYTECODE=1
export WORDX_PROMO_TMP=/path/to/external-scratch

python3 -B tools/promo/gen_audio.py --out "$WORDX_PROMO_TMP/promo/bgm.wav"
node tools/promo/render.mjs --stills
node tools/promo/render.mjs
```
