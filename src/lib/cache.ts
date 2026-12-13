import { listen } from '@tauri-apps/api/event';
import { cacheClear as clearAll, cachedTracks, isTauri, uncacheSong } from './api';
import type { Track } from './player';

const bus = new EventTarget();
let init: Promise<void> | null = null;
let listening = false;

const emit = () => bus.dispatchEvent(new Event('change'));

export function subscribeCache(fn: () => void) {
  const handler = () => fn();
  bus.addEventListener('change', handler);
  return () => bus.removeEventListener('change', handler);
}

export function initCache(): Promise<void> {
  if (!isTauri) return Promise.resolve();
  if (init) return init;
  init = (async () => {
    if (listening) return;
    listening = true;
    await Promise.all([
      listen('cache-changed', () => emit()),
      listen('cache-cleared', () => emit()),
    ]);
  })().catch((error) => {
    init = null;
    listening = false;
    throw error;
  });
  return init;
}

export async function listCached(): Promise<Track[]> {
  return cachedTracks();
}

export async function removeCached(id: string): Promise<number> {
  const bytes = await uncacheSong(id);
  emit();
  return bytes;
}

export async function clearCached(): Promise<number> {
  const bytes = await clearAll();
  emit();
  return bytes;
}
