import {
  createElement,
  Users,
  UserRound,
  ShieldCheck,
  Pencil,
  LogOut,
  Unplug,
  FilePlus2,
  History,
  Moon,
  Sun,
  CircleHelp,
  Settings2,
  RefreshCw,
  ChevronsDownUp,
  PanelLeftClose,
  Search,
  Star,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  PanelLeftOpen,
  Plus,
  Play,
  Database,
  ListIndentIncrease,
  Maximize,
  Minimize,
  Table2,
  SquareTerminal,
  Copy,
  Download,
  X,
  FileCode2,
  KeyRound,
  Eye,
  Zap,
  Columns3,
  ListOrdered,
  Folder,
  FolderOpen,
  Ellipsis,
  ChevronsUpDown,
  ArrowUp,
  ArrowDown,
  CalendarDays,
  CheckCircle2,
  CircleAlert,
  Trash2,
  FileText,
  ChevronsLeft,
  ChevronsRight,
  LoaderCircle,
  Clock3,
  CodeXml,
  GitBranchPlus,
  GitCommitHorizontal,
  Undo2,
  TableProperties,
} from 'lucide';

const icons = {
  Users,
  UserRound,
  ShieldCheck,
  Pencil,
  LogOut,
  Unplug,
  FilePlus2,
  History,
  Moon,
  Sun,
  CircleHelp,
  Settings2,
  RefreshCw,
  ChevronsDownUp,
  PanelLeftClose,
  Search,
  Star,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  PanelLeftOpen,
  Plus,
  Play,
  Database,
  ListIndentIncrease,
  Maximize,
  Minimize,
  Table2,
  SquareTerminal,
  Copy,
  Download,
  X,
  FileCode2,
  KeyRound,
  Eye,
  Zap,
  Columns3,
  ListOrdered,
  Folder,
  FolderOpen,
  Ellipsis,
  ChevronsUpDown,
  ArrowUp,
  ArrowDown,
  CalendarDays,
  CheckCircle2,
  CircleAlert,
  Trash2,
  FileText,
  ChevronsLeft,
  ChevronsRight,
  LoaderCircle,
  Clock3,
  CodeXml,
  GitBranchPlus,
  GitCommitHorizontal,
  Undo2,
  TableProperties,
};

export const $ = (id) => document.getElementById(id);
export const esc = (text) =>
  String(text)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
export const icon = (name, cls = '') =>
  createElement(icons[name], { class: cls, 'aria-hidden': 'true' }).outerHTML;
for (const el of document.querySelectorAll('[data-icon]')) {
  el.insertAdjacentHTML('afterbegin', icon(el.dataset.icon));
  if (el.title) el.setAttribute('aria-label', el.title);
}

let timer;
export function toast(text) {
  clearTimeout(timer);
  $('toast').textContent = text;
  $('toast').hidden = false;
  timer = setTimeout(() => ($('toast').hidden = true), 3000);
}

export function read(key, fallback) {
  try {
    return JSON.parse(localStorage.getItem('ferrum.' + key)) ?? fallback;
  } catch {
    return fallback;
  }
}

export function store(key, data) {
  try {
    localStorage.setItem('ferrum.' + key, JSON.stringify(data));
    return true;
  } catch {
    toast('浏览器存储不可用，设置仅在本次会话生效');
  }
}

// Keep a login scoped to this browser tab, including reloads.
let token;
try {
  token = sessionStorage.getItem('ferrum.session');
} catch {
  // Private browsing may block storage. An in-memory session still works.
}
export const signedIn = () => !!token;

export function setSession(value) {
  token = value;
  try {
    if (value) sessionStorage.setItem('ferrum.session', value);
    else sessionStorage.removeItem('ferrum.session');
  } catch {
    if (value) toast('无法保存会话，刷新后需重新登录');
  }
}

export function endSession() {
  setSession(null);
  $('modal').close();
  document.body.hidden = true;
  // Destroy editor, result and navigation state before accepting a new login.
  location.reload();
}

export async function api(route, data) {
  const headers = { 'X-FerrumDB': '1' };
  if (token) headers.Authorization = 'Bearer ' + token;
  const options = { headers };
  if (data !== undefined) {
    options.method = 'POST';
    if (data instanceof File) options.body = data;
    else {
      headers['Content-Type'] = 'application/json';
      options.body = JSON.stringify(data);
    }
  }
  const response = await fetch('/api/' + route, options);
  if (response.status === 401 && headers.Authorization && token) endSession();
  if (response.status === 403 && data?.name && token)
    window.dispatchEvent(new Event('ferrum:access-denied'));
  if (response.status === 413) throw Error('请求超出大小限制');
  const result = await response.json().catch(() => {
    throw Error('请求失败 (HTTP ' + response.status + ')');
  });
  if (!response.ok) {
    const error = Error(result.error);
    error.transactionClosed = result.transaction_closed === true;
    throw error;
  }
  return result;
}

const modal = $('modal');
modal.addEventListener('close', () => {
  if (!modal.open) modal.replaceChildren();
});
export function dialog(title, body, wide = false) {
  modal.classList.toggle('wide', wide);
  modal.innerHTML = `<div class="dialog-title"><strong class="ellip grow">${esc(title)}</strong>
    <button class="icon" title="关闭" data-dismiss>${icon('X')}</button></div>
    <div class="dialog-body">${body}</div>`;
  modal.querySelectorAll('[data-dismiss]').forEach((btn) => (btn.onclick = () => modal.close()));
  modal.showModal();
  return modal;
}

export function form(title, fields, submit, label = '确定') {
  dialog(
    title,
    `<form>${fields}<div class="error" role="alert"></div>
    <div class="actions"><button type="button" class="outline" data-dismiss>取消</button>
    <button class="primary" type="submit">${label}</button></div></form>`,
  );
  const el = modal.querySelector('form');
  el.onsubmit = async (e) => {
    e.preventDefault();
    const btn = el.querySelector('[type=submit]');
    btn.disabled = true;
    const error = el.querySelector('.error');
    error.textContent = '';
    try {
      await submit(Object.fromEntries(new FormData(el)));
      if (el.isConnected) modal.close();
    } catch (err) {
      error.textContent = err.message;
    } finally {
      btn.disabled = false;
    }
  };
  return el;
}

const menu = $('menu');
export function popup(anchor, options) {
  const pos = anchor.getBoundingClientRect();
  menu.innerHTML = Object.keys(options)
    .map((key) => `<button>${esc(key)}</button>`)
    .join('');
  menu.hidden = false;
  menu.style.right = innerWidth - pos.right + 'px';
  menu.style.top =
    (pos.bottom + menu.offsetHeight + 6 > innerHeight
      ? pos.top - menu.offsetHeight - 4
      : pos.bottom + 4) + 'px';
  menu.querySelectorAll('button').forEach(
    (btn) =>
      (btn.onclick = () => {
        menu.hidden = true;
        options[btn.textContent]();
      }),
  );
}
document.addEventListener('pointerdown', (e) => {
  if (!menu.contains(e.target)) menu.hidden = true;
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') menu.hidden = true;
});
window.addEventListener('resize', () => (menu.hidden = true));
