import { esc } from './ui';

export type Profile = { name: string; genres: string[] };

const KEY = 'melissm.profile';
const GENRES = ['Pop', 'Hip hop', 'R&B', 'Rock', 'Indie', 'Electronic', 'Metal', 'Jazz', 'Classical', 'K-pop', 'Country', 'Latin'];

export function getProfile(): Profile {
  try {
    const raw = localStorage.getItem(KEY);
    if (!raw) return { name: '', genres: [] };
    const p = JSON.parse(raw) as Partial<Profile>;
    return {
      name: typeof p.name === 'string' ? p.name.slice(0, 32) : '',
      genres: Array.isArray(p.genres) ? p.genres.filter((g): g is string => typeof g === 'string').slice(0, 4) : [],
    };
  } catch {
    return { name: '', genres: [] };
  }
}

export function saveProfile(profile: Profile) {
  localStorage.setItem(KEY, JSON.stringify({ name: profile.name.trim().slice(0, 32), genres: profile.genres.slice(0, 4) }));
  window.dispatchEvent(new Event('melissm:profile'));
}

export function onProfileChange(fn: () => void) {
  window.addEventListener('melissm:profile', fn);
  return () => window.removeEventListener('melissm:profile', fn);
}

export function openProfileModal() {
  const profile = getProfile();
  const back = document.createElement('div');
  back.className = 'modal-back fixed inset-0 z-[70] grid place-items-center bg-black/50 p-6 backdrop-blur-lg';
  back.innerHTML = `<div class="modal-card max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-[28px] bg-surface-container-high p-6 shadow-2xl shadow-black/50">
    <div class="flex items-center gap-4">
      <div id="pf-avatar" class="grid size-16 shrink-0 place-items-center rounded-full bg-primary text-2xl font-semibold text-on-primary"></div>
      <div><p class="text-xl font-medium">Your profile</p><p class="text-sm text-on-surface-variant">Saved only on this device.</p></div>
    </div>
    <label class="mt-6 block text-sm font-medium text-on-surface-variant">Name
      <input id="pf-name" type="text" maxlength="32" autocomplete="off" spellcheck="false" value="${esc(profile.name)}" placeholder="Your name" class="mt-2 w-full rounded-2xl bg-surface-container-highest px-4 py-3 text-on-surface outline-none" />
    </label>
    <p class="mt-5 text-sm font-medium text-on-surface-variant">Favourite genres</p>
    <div id="pf-genres" class="mt-2 flex flex-wrap gap-2">${GENRES.map((g) => `<button class="chip${profile.genres.includes(g) ? ' on' : ''}" data-genre="${esc(g)}">${esc(g)}</button>`).join('')}</div>
    <div class="mt-7 flex justify-end gap-2">
      <button data-no class="press h-12 rounded-full px-6 font-medium hover:bg-surface-container-highest">Cancel</button>
      <button data-yes class="press h-12 rounded-full px-6 font-medium text-primary hover:bg-primary/10">Save</button>
    </div>
  </div>`;
  document.body.appendChild(back);
  const field = back.querySelector<HTMLInputElement>('#pf-name')!;
  const avatar = back.querySelector<HTMLElement>('#pf-avatar')!;
  const paintAvatar = () => {
    const name = field.value.trim();
    avatar.textContent = name ? name[0]!.toUpperCase() : '?';
  };
  paintAvatar();
  const close = () => {
    document.removeEventListener('keydown', key, true);
    back.remove();
  };
  const key = (e: KeyboardEvent) => {
    if (e.key !== 'Escape') return;
    e.stopPropagation();
    close();
  };
  document.addEventListener('keydown', key, true);
  field.addEventListener('input', paintAvatar);
  back.querySelector('#pf-genres')!.addEventListener('click', (e) => {
    const chip = (e.target as HTMLElement).closest<HTMLElement>('[data-genre]');
    if (!chip) return;
    if (!chip.classList.contains('on') && back.querySelectorAll('#pf-genres .chip.on').length >= 4) return;
    chip.classList.toggle('on');
  });
  back.querySelector('[data-no]')!.addEventListener('click', close);
  back.querySelector('[data-yes]')!.addEventListener('click', () => {
    const genres = [...back.querySelectorAll<HTMLElement>('#pf-genres .chip.on')].map((c) => c.dataset.genre!);
    saveProfile({ name: field.value, genres });
    close();
  });
  back.addEventListener('click', (e) => {
    if (e.target === back) close();
  });
  field.focus();
  field.select();
}
