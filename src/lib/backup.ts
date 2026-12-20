import { open, save } from '@tauri-apps/plugin-dialog';
import {
  backupExport,
  backupRestore,
  backupWrite,
  getSettings,
  lyricsSetOffset,
  lyricsSetProvider,
  setAutoload,
  setDiscordRp,
  setEq,
  setHideExplicit,
  setPanelClose,
  setPitch,
  setRestoreQueue,
  setReverb,
  setSpeed,
} from './api';
import { setCrossfade, setQuality, setVolume, type Quality } from './player';
import { applyScaleSoon, loadOpts, pushTheme } from './theme';
import { confirmDialog } from './ui';
import { toast } from './toast';

const FILTERS = [{ name: 'Melissm backup', extensions: ['json'] }];

const localData = () => {
  const data: Record<string, string> = {};
  for (let i = 0; i < localStorage.length; i++) {
    const key = localStorage.key(i);
    if (!key?.startsWith('melissm.')) continue;
    const value = localStorage.getItem(key);
    if (value !== null) data[key] = value;
  }
  return data;
};

const applyLocal = (data: Record<string, string>) => {
  for (let i = localStorage.length - 1; i >= 0; i--) {
    const key = localStorage.key(i);
    if (key?.startsWith('melissm.')) localStorage.removeItem(key);
  }
  for (const [key, value] of Object.entries(data)) {
    if (key.startsWith('melissm.') && typeof value === 'string') localStorage.setItem(key, value);
  }
};

const syncRuntime = async () => {
  const settings = await getSettings();
  const volume = parseFloat(settings.volume ?? '1');
  const speed = parseFloat(settings.speed ?? '1');
  const pitch = parseFloat(settings.pitch ?? '1');
  const crossfade = parseInt(settings.crossfade ?? '0', 10);
  const offset = parseFloat(settings.lyrics_offset ?? '0');
  const reverb = parseFloat(settings.reverb ?? '0');
  if (Number.isFinite(volume)) setVolume(Math.min(1, Math.max(0, volume)));
  if (Number.isFinite(speed)) setSpeed(speed);
  if (Number.isFinite(pitch)) setPitch(pitch);
  if (Number.isFinite(crossfade)) setCrossfade(crossfade);
  if (Number.isFinite(offset)) void lyricsSetOffset(offset);
  if (Number.isFinite(reverb)) void setReverb(Math.min(1, Math.max(0, reverb)));
  if (['max', 'high', 'low', 'auto'].includes(settings.quality)) setQuality(settings.quality as Quality);
  try {
    const eq = JSON.parse(settings.eq ?? '[]');
    if (Array.isArray(eq) && eq.length === 10) eq.forEach((gain, band) => void setEq(band, +gain || 0));
  } catch {}
  void setAutoload(settings.autoload !== '0');
  void setRestoreQueue(settings.restore_queue !== '0');
  void setDiscordRp(settings.discord_rp !== '0');
  void setPanelClose(settings.panel_close !== '0');
  void setHideExplicit(localStorage.getItem('melissm.explicit') === '1');
  void lyricsSetProvider('lrclib', settings.lyr_lrclib !== '0');
  void lyricsSetProvider('lastwave', settings.lyr_lastwave !== '0');
  const opts = loadOpts();
  applyScaleSoon(opts);
  await pushTheme(opts, true);
  window.dispatchEvent(new Event('melissm:profile'));
  window.dispatchEvent(new Event('melissm:explicit'));
  window.dispatchEvent(new Event('melissm:art-quality'));
  window.dispatchEvent(new Event('melissm:lyr-offset'));
};

export async function exportBackup() {
  const json = await backupExport(localData());
  const path = await save({
    defaultPath: `melissm-backup-${new Date().toISOString().slice(0, 10)}.json`,
    filters: FILTERS,
  });
  if (!path) return false;
  await backupWrite(path, json);
  toast('Backup saved.', 'success');
  return true;
}

export async function restoreBackup() {
  const path = await open({ multiple: false, directory: false, filters: FILTERS });
  if (!path || Array.isArray(path)) return false;
  const ok = await confirmDialog(
    'Restore this backup? Your likes, playlists, history, settings and profile will be replaced. Cached songs stay on this device.',
    'Restore',
    false,
  );
  if (!ok) return false;
  const local = await backupRestore(path);
  applyLocal(local);
  await syncRuntime().catch(() => {});
  toast('Backup restored. Reloading…', 'success', 1800);
  setTimeout(() => location.reload(), 900);
  return true;
}
