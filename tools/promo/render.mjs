#!/usr/bin/env node
// Pure Node.js deterministic promo renderer (no npm/Playwright).
// Drives headless Google Chrome via CDP WebSocket -> pipes PNG frames to ffmpeg.

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const ROOT = path.resolve(import.meta.dirname, '..', '..');
const SCENE_URL = pathToFileURL(path.join(ROOT, 'tools', 'promo', 'scene.html')).href;
const CHROME_BIN = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const FFMPEG_BIN = '/opt/homebrew/bin/ffmpeg';

const SCRATCH_BASE = process.env.WORDX_PROMO_TMP || path.join(os.tmpdir(), 'wordx-promo');
const PROFILE_DIR = path.join(SCRATCH_BASE, 'chrome-profile');
const CACHE_DIR = path.join(PROFILE_DIR, 'cache');
const STILLS_DIR = path.join(SCRATCH_BASE, 'promo', 'stills');
const DEFAULT_WAV = path.join(SCRATCH_BASE, 'promo', 'bgm.wav');
const DEFAULT_PALETTE = path.join(SCRATCH_BASE, 'promo', 'palette.png');

const OUT_MP4 = path.join(ROOT, 'docs', 'assets', 'wordx-promo.mp4');
const OUT_GIF = path.join(ROOT, 'docs', 'assets', 'wordx-demo.gif');

const FPS = 30;
const DURATION_SEC = 26.0;
const TOTAL_FRAMES = Math.round(FPS * DURATION_SEC); // 780 frames

const GIF_FPS = 20; // 50ms exact centisecond delay (smooth 20 fps, zero judder)
const GIF_FRAMES = 280; // 14.0s crisp 720p showcase loop across all 5 acts (<= 4.5 MiB)

const args = process.argv.slice(2);
const STILLS_ONLY = args.includes('--stills');
const GIF_ONLY = args.includes('--gif-only');

function ensureDirs() {
  for (const dir of [PROFILE_DIR, CACHE_DIR, STILLS_DIR, path.join(SCRATCH_BASE, 'tmp'), path.dirname(OUT_MP4)]) {
    fs.mkdirSync(dir, { recursive: true });
  }
}

async function launchChrome() {
  const proc = spawn(
    CHROME_BIN,
    [
      '--headless=new',
      '--disable-gpu',
      '--no-sandbox',
      '--disable-dev-shm-usage',
      '--hide-scrollbars',
      '--window-size=1920,1080',
      '--remote-debugging-port=0',
      `--user-data-dir=${PROFILE_DIR}`,
      `--disk-cache-dir=${CACHE_DIR}`,
      'about:blank',
    ],
    {
      env: { ...process.env, TMPDIR: path.join(SCRATCH_BASE, 'tmp') },
      stdio: ['ignore', 'ignore', 'pipe'],
    }
  );

  const wsBrowserUrl = await new Promise((resolve, reject) => {
    let buf = '';
    const timer = setTimeout(() => reject(new Error('Chrome DevTools startup timeout')), 15000);
    proc.stderr.on('data', (chunk) => {
      buf += chunk.toString('utf8');
      const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m) {
        clearTimeout(timer);
        resolve(m[1]);
      }
    });
    proc.once('exit', (code) => {
      clearTimeout(timer);
      reject(new Error(`Chrome exited early with code ${code}: ${buf}`));
    });
  });

  const baseHttp = wsBrowserUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/browser\/.*$/, '');
  const targets = await (await fetch(`${baseHttp}/json/list`)).json();
  let pageTarget = targets.find((t) => t.type === 'page');
  if (!pageTarget) {
    pageTarget = await (await fetch(`${baseHttp}/json/new?about:blank`, { method: 'PUT' })).json();
  }
  return { proc, wsUrl: pageTarget.webSocketDebuggerUrl };
}

class CdpClient {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.nextId = 1;
    this.pending = new Map();
    this.events = new Map();
  }

  async connect() {
    await new Promise((resolve, reject) => {
      this.ws.addEventListener('open', resolve, { once: true });
      this.ws.addEventListener('error', reject, { once: true });
    });
    this.ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(typeof ev.data === 'string' ? ev.data : ev.data.toString());
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(msg.error.message || JSON.stringify(msg.error)));
        else resolve(msg.result);
      } else if (msg.method && this.events.has(msg.method)) {
        for (const fn of this.events.get(msg.method)) fn(msg.params);
      }
    });
  }

  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  waitFor(method) {
    return new Promise((resolve) => {
      const list = this.events.get(method) || [];
      const handler = (params) => {
        this.events.set(
          method,
          (this.events.get(method) || []).filter((f) => f !== handler)
        );
        resolve(params);
      };
      list.push(handler);
      this.events.set(method, list);
    });
  }

  close() {
    this.ws.close();
  }
}

function runFfmpeg(ffmpegArgs) {
  return new Promise((resolve, reject) => {
    const p = spawn(FFMPEG_BIN, ffmpegArgs, { stdio: ['ignore', 'pipe', 'pipe'] });
    let stderr = '';
    p.stderr.on('data', (d) => { stderr += d.toString('utf8'); });
    p.once('exit', (code) => {
      if (code === 0) resolve();
      else reject(new Error(`ffmpeg exited ${code}:\n${stderr}`));
    });
  });
}

async function renderGifFromChrome(cdp) {
  console.log(`Rendering ${GIF_FRAMES} lossless RGB PNG frames (${GIF_FPS} fps, 1280x720) -> ${OUT_GIF}`);
  const vf = [
    '[0:v]scale=1280:720:flags=lanczos,split[s0][s1]',
    '[s0]palettegen=max_colors=256:stats_mode=diff[p]',
    '[s1][p]paletteuse=dither=none:diff_mode=rectangle',
  ].join(';');

  const gifProc = spawn(
    FFMPEG_BIN,
    [
      '-y',
      '-f', 'image2pipe',
      '-vcodec', 'png',
      '-r', String(GIF_FPS),
      '-i', '-',
      '-filter_complex', vf,
      '-loop', '0',
      OUT_GIF,
    ],
    { stdio: ['pipe', 'ignore', 'pipe'] }
  );

  let gifErr = '';
  let ffExited = false;
  gifProc.stderr.on('data', (d) => { gifErr += d.toString('utf8'); });
  gifProc.stdin.on('error', () => {});
  const exitPromise = new Promise((resolve, reject) => {
    gifProc.once('exit', (code) => {
      ffExited = true;
      if (code === 0) resolve();
      else reject(new Error(`ffmpeg GIF encode failed (${code}):\n${gifErr}`));
    });
  });

  for (let frame = 0; frame < GIF_FRAMES; frame++) {
    if (ffExited) break;
    const t = (frame / (GIF_FRAMES - 1)) * DURATION_SEC;
    await cdp.send('Runtime.evaluate', { expression: `window.renderAt(${t.toFixed(4)})` });
    const { data } = await cdp.send('Page.captureScreenshot', { format: 'png' });
    const buf = Buffer.from(data, 'base64');
    if (!gifProc.stdin.write(buf)) {
      await new Promise((res) => gifProc.stdin.once('drain', res));
    }
    if ((frame + 1) % 100 === 0) {
      console.log(`  captured GIF frame ${frame + 1}/${GIF_FRAMES}`);
    }
  }

  gifProc.stdin.end();
  await exitPromise;
}

async function main() {
  ensureDirs();
  const { proc: chromeProc, wsUrl } = await launchChrome();
  const cdp = new CdpClient(wsUrl);

  try {
    await cdp.connect();
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1920,
      height: 1080,
      deviceScaleFactor: 1,
      mobile: false,
    });

    const loaded = cdp.waitFor('Page.loadEventFired');
    await cdp.send('Page.navigate', { url: SCENE_URL });
    await loaded;

    if (STILLS_ONLY) {
      const keyframes = [
        ['act1.png', 2.0],
        ['act2.png', 7.5],
        ['act3.png', 13.5],
        ['act4.png', 20.0],
        ['act5.png', 24.5],
      ];
      for (const [name, t] of keyframes) {
        await cdp.send('Runtime.evaluate', { expression: `window.renderAt(${t})` });
        const { data } = await cdp.send('Page.captureScreenshot', { format: 'png' });
        const outPath = path.join(STILLS_DIR, name);
        fs.writeFileSync(outPath, Buffer.from(data, 'base64'));
        console.log(`Captured ${outPath} @ t=${t}s`);
      }
      return;
    }

    if (GIF_ONLY) {
      await renderGifFromChrome(cdp);
      const gifSize = (fs.statSync(OUT_GIF).size / (1024 * 1024)).toFixed(2);
      console.log(`Done (--gif-only): wordx-demo.gif=${gifSize} MiB`);
      return;
    }

    if (!fs.existsSync(DEFAULT_WAV)) {
      throw new Error(`Missing soundtrack WAV at ${DEFAULT_WAV}. Run gen_audio.py first.`);
    }

    console.log(`Rendering ${TOTAL_FRAMES} frames (30 fps, ${DURATION_SEC}s) -> ${OUT_MP4}`);
    const ffmpegProc = spawn(
      FFMPEG_BIN,
      [
        '-y',
        '-f', 'image2pipe',
        '-vcodec', 'png',
        '-r', String(FPS),
        '-i', '-',
        '-i', DEFAULT_WAV,
        '-c:v', 'libx264',
        '-pix_fmt', 'yuv420p',
        '-crf', '23',
        '-preset', 'medium',
        '-movflags', '+faststart',
        '-c:a', 'aac',
        '-b:a', '128k',
        '-shortest',
        OUT_MP4,
      ],
      { stdio: ['pipe', 'ignore', 'pipe'] }
    );

    let ffErr = '';
    ffmpegProc.stderr.on('data', (d) => { ffErr += d.toString('utf8'); });

    for (let frame = 0; frame < TOTAL_FRAMES; frame++) {
      const t = frame / FPS;
      await cdp.send('Runtime.evaluate', { expression: `window.renderAt(${t.toFixed(4)})` });
      const { data } = await cdp.send('Page.captureScreenshot', { format: 'png' });
      const buf = Buffer.from(data, 'base64');
      if (!ffmpegProc.stdin.write(buf)) {
        await new Promise((res) => ffmpegProc.stdin.once('drain', res));
      }
      if ((frame + 1) % 150 === 0) {
        console.log(`  rendered ${frame + 1}/${TOTAL_FRAMES} frames`);
      }
    }

    ffmpegProc.stdin.end();
    await new Promise((resolve, reject) => {
      ffmpegProc.once('exit', (code) => {
        if (code === 0) resolve();
        else reject(new Error(`ffmpeg MP4 encode failed (${code}):\n${ffErr}`));
      });
    });

    await renderGifFromChrome(cdp);

    const mp4Size = (fs.statSync(OUT_MP4).size / (1024 * 1024)).toFixed(2);
    const gifSize = (fs.statSync(OUT_GIF).size / (1024 * 1024)).toFixed(2);
    console.log(`Done: wordx-promo.mp4=${mp4Size} MiB, wordx-demo.gif=${gifSize} MiB`);
  } finally {
    cdp.close();
    chromeProc.kill('SIGTERM');
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
