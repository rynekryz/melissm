import { invoke } from '@tauri-apps/api/core';
import type { PerfMode } from './perf';
import type { Track } from './player';
import type { AlbumPage, ArtistPage, PlaylistMeta, SearchSection, Section } from './types';

export type KWord = { t: string; s: number };
export type KLine = { text: string; start: number; words: KWord[] | null };
export type Lyrics = { synced: string | null; plain: string | null; karaoke: KLine[] | null; provider: string; custom: boolean };
export type ThemeMode = 'auto' | 'dark' | 'light';
export type ThemeSource = { wallpaper: null } | { artwork: null } | { color: string };

export const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
export const search = (query: string) => invoke<Track[]>('search', { query });
export const suggestions = (input: string) => invoke<string[]>('suggestions', { input });
export const setHideExplicit = (enabled: boolean) => invoke('set_hide_explicit', { enabled });
export const setDiscordRp = (enabled: boolean) => invoke('set_discord_rp', { enabled });
export const setDiscordLyric = (id: string, text: string) => invoke('discord_set_lyric', { id, text });
export const getDiscordLyric = (id: string) => invoke<string>('discord_get_lyric', { id });
export const setProfileName = (name: string) => invoke('set_profile_name', { name });
export const openExternal = (url: string) => invoke('open_external', { url });
export const loadMoreQueue = () => invoke<boolean>('load_more_queue');
export const searchSections = (query: string, filter: string) =>
  invoke<SearchSection[]>('search_sections', { query, filter });
export const playlistsForYou = (query: string) => invoke<Track[]>('playlists_for_you', { query });
export const home = () => invoke<Section[]>('home');
export const album = (id: string) => invoke<AlbumPage>('album', { id });
export const albumMore = (token: string) => invoke<[Track[], string | null]>('album_more', { token });
export const setAutoload = (enabled: boolean) => invoke('set_autoload', { enabled });
export const artist = (id: string) => invoke<ArtistPage>('artist', { id });
export const lyrics = (t: Track) =>
  invoke<Lyrics>('lyrics', { id: t.id, title: t.title, artist: t.artist, album: t.album, duration: t.duration });
export const lyricsGetCustom = (id: string) => invoke<string | null>('lyrics_get_custom', { id });
export const lyricsSaveCustom = (id: string, text: string) => invoke('lyrics_save_custom', { id, text });
export const lyricsDeleteCustom = (id: string) => invoke('lyrics_delete_custom', { id });
export const lyricsSetProvider = (provider: string, enabled: boolean) => invoke('lyrics_set_provider', { provider, enabled });
export const lyricsSetOffset = (offset: number) => invoke('lyrics_set_offset', { offset });
export const setPanelClose = (enabled: boolean) => invoke('set_panel_close', { enabled });
export const setTheme = (theme: { mode: ThemeMode; scheme: string; source: ThemeSource }) =>
  invoke<Record<string, string>>('set_theme', { theme });
export const systemScale = () => invoke<number>('system_scale');
export const setSpeed = (value: number) => invoke('set_speed', { value });
export const setPitch = (value: number) => invoke('set_pitch', { value });
export const setEq = (band: number, gain: number) => invoke('set_eq', { band, gain });
export const setReverb = (value: number) => invoke('set_reverb', { value });
export const setRestoreQueue = (enabled: boolean) => invoke('set_restore_queue', { enabled });
export const setSleepTimer = (minutes: number | null, endOfTrack = false) =>
  invoke('set_sleep_timer', { minutes, endOfTrack });
export const setCrossfade = (seconds: number) => invoke('set_crossfade', { seconds });
export const setVisualizer = (enabled: boolean) => invoke('set_visualizer', { enabled });
export const setPerf = (mode: PerfMode) => invoke('set_perf', { mode });
export const setVisualizerActive = (active: boolean) => invoke('set_visualizer_active', { active });
let settingsInFlight: Promise<Record<string, string>> | null = null;
export const getSettings = () => {
  if (!settingsInFlight) {
    settingsInFlight = invoke<Record<string, string>>('get_settings').finally(() => {
      settingsInFlight = null;
    });
  }
  return settingsInFlight;
};
export const cacheInfo = () => invoke<number>('cache_info');
export const cachedTracks = () => invoke<Track[]>('cached_tracks');
export const uncacheSong = (id: string) => invoke<number>('uncache_song', { id });
export const cachedArts = (ids: string[]) => invoke<[string, string][]>('cached_arts', { ids });
export const cacheClear = () => invoke<number>('cache_clear');
export type StorageStats = { audio: number; art: number; audio_count: number; art_count: number; limit: number };
export type OptimizeResult = { removed: number; freed: number; stats: StorageStats };
export const storageStats = () => invoke<StorageStats>('storage_stats');
export const storageClearAudio = () => invoke<StorageStats>('storage_clear_audio');
export const storageClearArt = () => invoke<StorageStats>('storage_clear_art');
export const storageOptimize = () => invoke<OptimizeResult>('storage_optimize');
export const setAutoClean = (enabled: boolean, days: number) => invoke('set_auto_clean', { enabled, days });
export const setCacheEnabled = (enabled: boolean) => invoke('set_cache_enabled', { enabled });
export const setCacheLimit = (limit: number) => invoke<StorageStats>('set_cache_limit', { limit });
export const networkOk = () => invoke<boolean>('network_ok');
export const backupExport = (local: Record<string, string>) => invoke<string>('backup_export', { local });
export const backupWrite = (path: string, data: string) => invoke('backup_write', { path, data });
export const backupRestore = (path: string) => invoke<Record<string, string>>('backup_restore', { path });
export const likesList = () => invoke<Track[]>('likes_list');
export const historyList = () => invoke<Track[]>('history_list');
export const playlistsList = () => invoke<PlaylistMeta[]>('playlists_list');
export const playlistCreate = (name: string) => invoke<number>('playlist_create', { name });
export const playlistRename = (id: number, name: string) => invoke('playlist_rename', { id, name });
export const playlistDelete = (id: number) => invoke('playlist_delete', { id });
export const playlistTracks = (id: number) => invoke<Track[]>('playlist_tracks', { id });
export const playlistAdd = (id: number, track: Track, afterId?: string | null) =>
  invoke('playlist_add', { id, track, afterId: afterId ?? null });
export const playlistRemove = (id: number, trackId: string) => invoke('playlist_remove', { id, trackId });
export const playlistMove = (id: number, from: number, to: number) => invoke('playlist_move', { id, from, to });
export const storeImport = (likes: Track[], history: Track[]) => invoke('store_import', { likes, history });
