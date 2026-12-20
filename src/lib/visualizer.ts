import { listen } from '@tauri-apps/api/event';
import { getSettings, isTauri, setVisualizerActive } from './api';
import { normalizePerf, onPerf, readPerf, type PerfMode } from './perf';
import { subscribe } from './player';

type Config = { enabled: boolean };

export function mountVisualizer(canvas: HTMLCanvasElement) {
  const ctx = canvas.getContext('2d');
  if (!ctx) return { setOpen: (_open: boolean) => {} };
  let config: Config = { enabled: true };
  let open = false;
  let active = false;
  let perf: PerfMode = readPerf();
  let frame = 0;
  let lastFrame = 0;
  let width = 0;
  let height = 0;
  let colors = ['#d0bcff', '#efb8c8'];
  let target = new Float32Array(48);
  let level = new Float32Array(48);
  let colorAt = 0;
  let lastBand = 0;
  let ready = false;
  let playing = false;
  let decaying = false;

  const reduced = window.matchMedia('(prefers-reduced-motion: reduce)');

  const readColors = () => {
    const style = getComputedStyle(canvas);
    const primary = style.getPropertyValue('--md-sys-color-primary').trim();
    const tertiary = style.getPropertyValue('--md-sys-color-tertiary').trim();
    if (primary) colors[0] = primary;
    if (tertiary) colors[1] = tertiary;
  };

  const resize = () => {
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    width = canvas.clientWidth;
    height = canvas.clientHeight;
    canvas.width = Math.max(1, Math.round(width * dpr));
    canvas.height = Math.max(1, Math.round(height * dpr));
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  };

  const normalize = (v: number) => {
    if (!Number.isFinite(v)) return 0;
    const n = v < 0 ? (v + 70) / 58 : v <= 1 ? v : 1;
    return Math.max(0, Math.min(1, n)) ** 0.8;
  };

  const barPath = (x: number, y: number, w: number, h: number, r: number) => {
    const rr = Math.min(r, w / 2, h / 2);
    ctx.beginPath();
    ctx.moveTo(x + rr, y);
    ctx.lineTo(x + w - rr, y);
    ctx.quadraticCurveTo(x + w, y, x + w, y + rr);
    ctx.lineTo(x + w, y + h);
    ctx.lineTo(x, y + h);
    ctx.lineTo(x, y + rr);
    ctx.quadraticCurveTo(x, y, x + rr, y);
    ctx.closePath();
  };

  const draw = () => {
    if (!width || !height) return;
    const now = performance.now();
    if (now - colorAt > 800) {
      readColors();
      colorAt = now;
    }
    ctx.clearRect(0, 0, width, height);
    const count = Math.max(32, Math.min(112, Math.floor(width / 16)));
    const gap = Math.max(2, width / count * 0.38);
    const bar = (width - gap * (count - 1)) / count;
    const half = count / 2;
    const base = height;
    const max = height * 0.42;
    const gradient = ctx.createLinearGradient(0, base - max, 0, base);
    gradient.addColorStop(0, colors[1]);
    gradient.addColorStop(0.55, colors[0]);
    gradient.addColorStop(1, colors[0]);
    ctx.globalCompositeOperation = 'lighter';
    ctx.globalAlpha = 0.62;
    ctx.fillStyle = gradient;
    for (let i = 0; i < count; i++) {
      const band = i < half ? half - 1 - i : i - half;
      const src = Math.min(target.length - 1, Math.floor((band / half) * target.length));
      const v = level[src];
      const h = Math.max(bar, (4 + v * max) * (1 - band / count * 0.24));
      const x = i * (bar + gap);
      const y = base - h;
      barPath(x, y, bar, h, bar / 2);
      ctx.fill();
    }
    ctx.globalAlpha = 1;
    ctx.globalCompositeOperation = 'source-over';
  };

  const smooth = (dt: number) => {
    const attack = 1 - Math.exp(-30 * dt);
    const release = 1 - Math.exp(-6 * dt);
    for (let i = 0; i < target.length; i++) {
      const diff = target[i] - level[i];
      level[i] += diff * (diff > 0 ? attack : release);
      if (level[i] < 0.002) level[i] = 0;
    }
  };

  const loop = (now: number) => {
    frame = 0;
    if (!active || (perf === 'battery' && !decaying)) return;
    if (!lastFrame) lastFrame = now;
    const dt = Math.min(0.05, (now - lastFrame) / 1000);
    lastFrame = now;
    smooth(dt);
    draw();
    if (perf !== 'battery') frame = requestAnimationFrame(loop);
    else if (level.some((v) => v > 0)) frame = requestAnimationFrame(loop);
    else decaying = false;
  };
  const startLoop = () => {
    if (frame) return;
    lastFrame = 0;
    frame = requestAnimationFrame(loop);
  };
  const stopLoop = () => {
    if (frame) cancelAnimationFrame(frame);
    frame = 0;
    lastFrame = 0;
  };
  const sync = () => {
    const next = config.enabled && open && !document.hidden && !reduced.matches && isTauri;
    if (next === active) {
      if (active && (perf !== 'battery' || decaying)) startLoop();
      else stopLoop();
      return;
    }
    active = next;
    void setVisualizerActive(active).catch(() => {});
    if (active) {
      resize();
      readColors();
      lastBand = performance.now();
      if (!playing) {
        target.fill(0);
        decaying = level.some((v) => v > 0);
      }
      if (perf !== 'battery' || decaying) startLoop();
      else draw();
    } else {
      stopLoop();
      ctx.clearRect(0, 0, width, height);
    }
  };
  onPerf((mode) => {
    if (mode === perf) return;
    perf = mode;
    if (!active) return;
    if (mode !== 'battery' || decaying) startLoop();
    else {
      stopLoop();
      draw();
    }
  });

  if (isTauri) {
    subscribe((s) => {
      if (s.playing === playing) return;
      playing = s.playing;
      if (playing) return;
      target.fill(0);
      lastBand = performance.now();
      decaying = level.some((v) => v > 0);
      if (active && decaying) startLoop();
    });
    void listen<number[]>('audio-spectrum', (event) => {
      if (!active || !playing) return;
      const values = event.payload;
      if (values.length !== target.length) {
        target = new Float32Array(values.length);
        level = new Float32Array(values.length);
      }
      for (let i = 0; i < values.length; i++) target[i] = normalize(values[i]);
      const now = performance.now();
      const dt = lastBand ? Math.min(0.05, (now - lastBand) / 1000) : 1 / 60;
      lastBand = now;
      decaying = false;
      if (perf === 'battery') {
        if (frame) stopLoop();
        smooth(dt);
        draw();
      }
    }).then(() => {
      ready = true;
      sync();
    });
    void getSettings()
      .then((s) => {
        config = { enabled: s.visualizer !== '0' };
        perf = normalizePerf(s.perf);
        sync();
      })
      .catch(() => {});
  }

  window.addEventListener('melissm:visualizer', (event) => {
    const detail = (event as CustomEvent<Config>).detail;
    config = { enabled: detail.enabled };
    sync();
  });
  document.addEventListener('visibilitychange', sync);
  reduced.addEventListener('change', sync);
  const observer = new ResizeObserver(() => {
    if (!canvas.isConnected) {
      observer.disconnect();
      return;
    }
    resize();
    if (active) draw();
  });
  observer.observe(canvas);

  return {
    setOpen(next: boolean) {
      open = next;
      if (ready || !isTauri) sync();
    },
  };
}
