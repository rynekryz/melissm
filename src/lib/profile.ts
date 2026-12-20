import { esc } from './ui';
import { isTauri, setProfileName } from './api';

export type Profile = { name: string; genres: string[]; photo: string };

const KEY = 'melissm.profile';
const GENRES = ['Pop', 'Hip hop', 'R&B', 'Rock', 'Indie', 'Electronic', 'Lo-fi', 'Phonk', 'Funk', 'Metal', 'Jazz', 'Classical', 'K-pop', 'Country', 'Latin'];

export function getProfile(): Profile {
  try {
    const raw = localStorage.getItem(KEY);
    if (!raw) return { name: '', genres: [], photo: '' };
    const p = JSON.parse(raw) as Partial<Profile>;
    return {
      name: typeof p.name === 'string' ? p.name.slice(0, 32) : '',
      genres: Array.isArray(p.genres) ? p.genres.filter((g): g is string => typeof g === 'string').slice(0, 4) : [],
      photo: typeof p.photo === 'string' && p.photo.startsWith('data:image/') ? p.photo : '',
    };
  } catch {
    return { name: '', genres: [], photo: '' };
  }
}

export function saveProfile(profile: Profile) {
  localStorage.setItem(
    KEY,
    JSON.stringify({
      name: profile.name.trim().slice(0, 32),
      genres: profile.genres.slice(0, 4),
      photo: profile.photo.startsWith('data:image/') ? profile.photo : '',
    }),
  );
  window.dispatchEvent(new Event('melissm:profile'));
}

export function onProfileChange(fn: () => void) {
  window.addEventListener('melissm:profile', fn);
  return () => window.removeEventListener('melissm:profile', fn);
}

const syncProfileName = () => {
  if (isTauri) void setProfileName(getProfile().name).catch(() => {});
};

syncProfileName();
window.addEventListener('melissm:profile', syncProfileName);

const readPhoto = (file: File) =>
  new Promise<string>((resolve, reject) => {
    const url = URL.createObjectURL(file);
    const img = new Image();
    img.onload = () => {
      const size = Math.min(img.naturalWidth, img.naturalHeight);
      const canvas = document.createElement('canvas');
      canvas.width = 256;
      canvas.height = 256;
      const ctx = canvas.getContext('2d');
      if (!ctx) {
        URL.revokeObjectURL(url);
        reject(new Error('canvas'));
        return;
      }
      ctx.drawImage(img, (img.naturalWidth - size) / 2, (img.naturalHeight - size) / 2, size, size, 0, 0, 256, 256);
      URL.revokeObjectURL(url);
      resolve(canvas.toDataURL('image/jpeg', 0.84));
    };
    img.onerror = () => {
      URL.revokeObjectURL(url);
      reject(new Error('image'));
    };
    img.src = url;
  });

export function openProfileModal() {
  const profile = getProfile();
  const back = document.createElement('div');
  back.className = 'modal-back fixed inset-0 z-[70] grid place-items-center bg-black/50 p-6 backdrop-blur-lg';
  back.innerHTML = `<div class="modal-card max-h-[90vh] w-full max-w-lg overflow-y-auto rounded-[28px] bg-surface-container-high p-6 shadow-2xl shadow-black/50">
    <div class="flex items-center gap-4">
      <button id="pf-avatar" type="button" class="press group relative grid size-16 shrink-0 place-items-center overflow-hidden rounded-full bg-primary text-2xl font-semibold text-on-primary" aria-label="Choose profile picture">
        <span id="pf-avatar-text"></span>
        <img id="pf-avatar-img" alt="" class="absolute inset-0 size-full object-cover hidden" />
        <span class="absolute inset-0 grid place-items-center bg-black/45 opacity-0 transition-opacity group-hover:opacity-100"><span class="ms text-white">photo_camera</span></span>
      </button>
      <input id="pf-photo" type="file" accept="image/png,image/jpeg,image/webp,image/gif" class="hidden" />
      <div>
        <p class="text-xl font-medium">Your profile</p>
        <p class="text-sm text-on-surface-variant">Saved only on this device.</p>
        <button id="pf-remove" type="button" class="mt-2 hidden text-sm font-medium text-primary hover:underline">Remove photo</button>
      </div>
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
  const picker = back.querySelector<HTMLInputElement>('#pf-photo')!;
  const text = back.querySelector<HTMLElement>('#pf-avatar-text')!;
  const image = back.querySelector<HTMLImageElement>('#pf-avatar-img')!;
  const remove = back.querySelector<HTMLElement>('#pf-remove')!;
  let photo = profile.photo;
  const paintAvatar = () => {
    const name = field.value.trim();
    if (photo) {
      image.src = photo;
      image.classList.remove('hidden');
      text.classList.add('hidden');
      remove.classList.remove('hidden');
    } else {
      image.removeAttribute('src');
      image.classList.add('hidden');
      text.classList.remove('hidden');
      remove.classList.add('hidden');
      text.textContent = name ? name[0]!.toUpperCase() : '?';
    }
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
  back.querySelector('#pf-avatar')!.addEventListener('click', () => picker.click());
  picker.addEventListener('change', async () => {
    const file = picker.files?.[0];
    if (!file) return;
    photo = await readPhoto(file).catch(() => photo);
    paintAvatar();
  });
  remove.addEventListener('click', () => {
    photo = '';
    picker.value = '';
    paintAvatar();
  });
  back.querySelector('#pf-genres')!.addEventListener('click', (e) => {
    const chip = (e.target as HTMLElement).closest<HTMLElement>('[data-genre]');
    if (!chip) return;
    if (!chip.classList.contains('on') && back.querySelectorAll('#pf-genres .chip.on').length >= 4) return;
    chip.classList.toggle('on');
  });
  back.querySelector('[data-no]')!.addEventListener('click', close);
  back.querySelector('[data-yes]')!.addEventListener('click', () => {
    const genres = [...back.querySelectorAll<HTMLElement>('#pf-genres .chip.on')].map((c) => c.dataset.genre!);
    saveProfile({ name: field.value, genres, photo });
    close();
  });
  back.addEventListener('click', (e) => {
    if (e.target === back) close();
  });
  field.focus();
  field.select();
}
