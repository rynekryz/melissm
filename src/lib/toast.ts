type ToastKind = 'info' | 'success' | 'error';

let host: HTMLElement | null = null;

const ensureHost = () => {
  if (host?.isConnected) return host;
  host = document.createElement('div');
  host.id = 'toast-host';
  document.body.appendChild(host);
  return host;
};

export function toast(message: string, kind: ToastKind = 'info', duration = 3600) {
  if (typeof document === 'undefined') return;
  const el = document.createElement('div');
  el.className = `toast toast-${kind}`;
  el.textContent = message;
  ensureHost().appendChild(el);
  requestAnimationFrame(() => el.classList.add('on'));
  const close = () => {
    el.classList.remove('on');
    setTimeout(() => el.remove(), 260);
  };
  setTimeout(close, duration);
  el.addEventListener('click', close);
}
