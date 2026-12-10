export type PerfMode = 'max' | 'balanced' | 'battery';

const KEY = 'melissm.perf';

export const normalizePerf = (value?: string | null): PerfMode =>
  value === 'max' || value === 'battery' ? value : 'balanced';

export const readPerf = (): PerfMode => normalizePerf(localStorage.getItem(KEY));

export const applyPerf = (mode: PerfMode) => {
  const api = (window as unknown as { __melissmPerf?: { setMode: (mode: PerfMode) => void } }).__melissmPerf;
  if (api) {
    api.setMode(mode);
  } else {
    localStorage.setItem(KEY, mode);
    document.documentElement.dataset.perf = mode;
    document.documentElement.classList.toggle('battery-saver', mode === 'battery');
  }
  window.dispatchEvent(new CustomEvent('melissm:perf', { detail: { mode } }));
};

export const onPerf = (fn: (mode: PerfMode) => void) => {
  const handler = (event: Event) => fn((event as CustomEvent<{ mode: PerfMode }>).detail.mode);
  window.addEventListener('melissm:perf', handler);
  return () => window.removeEventListener('melissm:perf', handler);
};
