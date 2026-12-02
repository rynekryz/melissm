import { listen } from '@tauri-apps/api/event';
import {
  cacheClear as clearAll,
  cachedIds,
  cachedTracks,
  cacheSong,
  isTauri,
  uncacheSong,
} from './api';
import { toast } from './toast';
import type { Track } from './player';

const bus = new EventTarget();
let ids = new Set<string>();
let init: Promise<void> | null = null;
let listening = false;

const emit = () => bus.dispatchEvent(new Event('change'));

export const paintCacheButtons = () => {
  document.querySelectorAll<HTMLElement>('[data-cache-id]').forEach((button) => {
    const id = button.dataset.cacheId;
    if (!id) return;
    const on = ids.has(id);
    const icon = button.querySelector<HTMLElement>('.ms');
    if (icon) {
      icon.textContent = on ? 'download_done' : 'download';
      icon.className = `ms ${on ? 'fill text-primary' : 'text-on-surface-variant'}`;
    }
    button.setAttribute('aria-label', on ? 'Remove from cache' : 'Cache song');
    button.dataset.on = String(on);
  });
};

const publish = () => {
  paintCacheButtons();
  emit();
};

export const isCached = (id: string) => ids.has(id);
export const getCachedIds = () => ids;

export function subscribeCache(fn: () => void) {
  const handler = () => fn();
  bus.addEventListener('change', handler);
  return () => bus.removeEventListener('change', handler);
}

export function initCache(): Promise<void> {
  if (!isTauri) return Promise.resolve();
  if (init) return init;
  init = (async () => {
    try {
      ids = new Set(await cachedIds());
    } catch {}
    publish();
    if (listening) return;
    listening = true;
    await listen<[string, boolean]>('cache-changed', (event) => {
      const [id, on] = event.payload;
      if (on) ids.add(id);
      else ids.delete(id);
      publish();
    });
    await listen('cache-cleared', () => {
      ids.clear();
      publish();
    });
  })().catch((error) => {
    init = null;
    throw error;
  });
  return init;
}

export async function listCached(): Promise<Track[]> {
  const tracks = await cachedTracks();
  ids = new Set(tracks.map((track) => track.id));
  paintCacheButtons();
  return tracks;
}

export async function toggleCache(track: Track): Promise<boolean> {
  if (!isTauri) return false;
  const on = ids.has(track.id);
  if (on) {
    await uncacheSong(track.id);
    ids.delete(track.id);
  } else {
    await cacheSong(track);
    ids.add(track.id);
  }
  publish();
  return !on;
}

export async function removeCached(id: string): Promise<number> {
  const bytes = await uncacheSong(id);
  ids.delete(id);
  publish();
  return bytes;
}

export async function clearCached(): Promise<number> {
  const bytes = await clearAll();
  ids.clear();
  publish();
  return bytes;
}

type CacheOptions = {
  signal?: AbortSignal;
  onProgress?: (done: number, total: number) => void;
};

export async function cacheTracks(
  tracks: Track[],
  opts: CacheOptions = {},
): Promise<{ done: number; failed: number; aborted: boolean }> {
  let done = 0;
  let failed = 0;
  for (const track of tracks) {
    if (opts.signal?.aborted) return { done, failed, aborted: true };
    try {
      await cacheSong(track);
      ids.add(track.id);
      done++;
      publish();
      opts.onProgress?.(done, tracks.length);
    } catch {
      failed++;
    }
  }
  return { done, failed, aborted: false };
}

export function bindCacheAll(button: HTMLButtonElement, getTracks: () => Track[]) {
  let controller: AbortController | null = null;
  const reset = () => {
    controller = null;
    button.innerHTML = '<span class="ms">download</span>Cache all';
  };
  button.addEventListener('click', async () => {
    if (controller) {
      controller.abort();
      return;
    }
    const tracks = getTracks().filter((track) => !ids.has(track.id));
    if (!tracks.length) {
      toast('All songs are already cached.', 'info');
      return;
    }
    controller = new AbortController();
    button.innerHTML = '<span class="ms">close</span>Cancel';
    const result = await cacheTracks(tracks, {
      signal: controller.signal,
      onProgress: (done, total) => {
        button.innerHTML = `<span class="ms">download</span>Caching ${done}/${total}`;
      },
    });
    const aborted = result.aborted;
    reset();
    if (aborted) toast('Caching cancelled.', 'info');
    else if (result.failed) toast(`Cached ${result.done} songs. ${result.failed} failed.`, 'error', 5000);
    else toast(`Cached ${result.done} songs.`, 'success');
  });
}
