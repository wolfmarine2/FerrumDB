import { $, icon, esc, read, store, toast, dialog, form, api, signedIn } from './ui.js';
import { authenticate } from './auth.js';
import { openAdmin } from './admin.js';
import { editor, selection, openDocument, clearDocument, configure, formatDocument } from './editor.js';
import { showResults, onEdit } from './results.js';
import { isCommand } from './dialects.js';
import { Transaction } from './transactions.js';
import * as nav from './navigator.js';

const demo = 'store_demo.db';
const orderQuery = `-- 查询最近的订单及客户信息
SELECT o.id AS order_id, c.name AS customer_name,
       c.city, o.status, o.total_amount, o.created_at
FROM orders AS o
JOIN customers AS c ON o.customer_id = c.id
ORDER BY o.created_at DESC
LIMIT 100;`;

const examples = [
  { title: '每日销售汇总', name: demo, sql: 'SELECT * FROM daily_sales\nORDER BY day DESC;' },
  {
    title: '客户消费排行',
    name: demo,
    sql: 'SELECT name, city, completed_orders, total_spent\nFROM customer_summary\nORDER BY total_spent DESC\nLIMIT 10;',
  },
];
let user;
let saved = [];
let savedKey;
const history = [];
const tabs = [];
const main = document.querySelector('main');
const mobile = matchMedia('(max-width:760px)');
const prefs = read('prefs', { font: 14, limit: 500, history: true });
const panes = $('panes');
let active;
let counter = 0;

$('admin').onclick = () => openAdmin();
$('empty-refresh').onclick = () => $('refresh').click();

function setTheme(dark) {
  document.documentElement.classList.toggle('dark', dark);
  $('theme').innerHTML = icon(dark ? 'Sun' : 'Moon');
  store('dark', dark);
}
setTheme(read('dark', false));
$('theme').onclick = () => setTheme(!document.documentElement.classList.contains('dark'));

function applyPrefs() {
  document.documentElement.style.setProperty('--font', prefs.font + 'px');
  $('limit').value = prefs.limit;
  if (!prefs.history) history.length = 0;
}
applyPrefs();
$('settings').onclick = () => {
  const options = (values, current) =>
    values.map((v) => `<option ${v === current ? 'selected' : ''}>${v}</option>`).join('');
  form(
    '偏好设置',
    `<label class="field">编辑器字号（px）<select name="font">${options([12, 13, 14, 15, 16, 18, 20], prefs.font)}</select></label>
    <label class="field">默认最大返回行数<select name="limit">${options([100, 500, 1000, 5000], prefs.limit)}</select></label>
    <label><input type="checkbox" name="history" ${prefs.history ? 'checked' : ''}> 保留当前页面的查询历史</label>
    <p class="help">关闭后会清空历史。收藏和偏好设置保存在此浏览器中。</p>`,
    (data) => {
      prefs.font = Number(data.font);
      prefs.limit = Number(data.limit);
      prefs.history = !!data.history;
      store('prefs', prefs);
      applyPrefs();
    },
    '保存',
  );
};

function renderTabs() {
  $('tabs').innerHTML = tabs
    .map(
      (t, i) => `<div class="tab ${t === active ? 'active' : ''}">
    <button data-switch="${i}" title="${esc(t.name)}">${icon(t.preview ? 'Table2' : 'FileCode2')}
      <span class="ellip">${esc(t.title)}${t.dirty ? ' •' : ''}</span>
      ${t.tx.state !== 'auto' ? '<span class="tx-tag">' + (t.tx.state === 'active' ? '事务' : '待处理') + '</span>' : ''}</button>
      <button class="icon" title="关闭查询" data-close="${i}">${icon('X')}</button></div>`,
    )
    .join('');
  $('tabs').querySelector('.active')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
}

function metadata() {
  const name = active?.name ?? nav.currentDb();
  const driver = nav.driver(name);
  const error = nav.loadError(name);
  const status = !driver ? '未连接' : error ? '元数据加载失败' : '已连接';
  $('status').innerHTML =
    `<span class="dot${error || !driver ? ' offline' : ''}"></span>${status}${name ? ' · ' + esc(name) : ''}`;
  $('driver').textContent = driver || '';
  if (!active) return;
  const dialect = nav.profile(active.name)?.dialect;
  $('language').textContent = isCommand(dialect) ? 'JSON' : 'SQL';
  configure(dialect, nav.objects(active.name));
  syncToolbar();
}

function busy(tab) {
  return tab.loading || tab.action || tab.editing;
}

function syncToolbar() {
  if (!active) return;
  const tx = active.tx;
  const profile = nav.profile(active.name);
  $('run').disabled = busy(active) || !profile || !tx.canRun;
  $('db').disabled = busy(active) || tx.unresolved;
  $('tx-tools').hidden = !profile?.transactions && tx.state === 'auto';
  $('tx-begin').hidden = tx.unresolved || !profile?.transactions;
  $('tx-commit').hidden = tx.state !== 'active';
  $('tx-rollback').hidden = !tx.unresolved;
  $('tx-auto').hidden = tx.state !== 'closed';
  const status = { active: '事务中', unknown: '状态未知', closed: '事务已结束' };
  const progress = { begin: '正在开启…', commit: '正在提交…', rollback: '正在回滚…' };
  $('tx-status').textContent = progress[active.action] || status[tx.state] || '';
  $('tx-status').hidden = !$('tx-status').textContent;
  $('tx-tools')
    .querySelectorAll('button')
    .forEach((btn) => (btn.disabled = busy(active)));
  $('run').innerHTML = active.loading ? icon('LoaderCircle', 'spin') + '运行中' : icon('Play') + '运行';
  $('save').classList.toggle(
    'starred',
    saved.some((s) => s.sql === editor.state.doc.toString() && s.name === active.name),
  );
}

function transactionHint(tab) {
  if (tab.tx.state === 'unknown') return '暂时无法确认事务状态，请尝试回滚并核实数据库中的实际结果。';
  if (tab.tx.state === 'closed') return '请重新开始事务或选择自动提交，再执行查询。';
  return '';
}

async function transaction(action) {
  const tab = active;
  if (busy(tab)) return;
  tab.action = action;
  syncToolbar();
  try {
    await tab.tx.action(tab.name, action);
    Object.assign(tab, { result: null, error: null, log: false, search: '' });
    const warning = ['MySQL', 'MariaDB'].includes(nav.driver(tab.name))
      ? '。非事务表的写入无法回滚'
      : '';
    const messages = {
      begin: '已开始事务，空闲 120 秒后自动回滚' + warning,
      commit: '已提交事务',
      rollback: '已回滚事务' + warning,
      auto: '已返回自动提交模式',
    };
    toast(tab.title + ' · ' + messages[action]);
    if (action === 'commit') nav.load(tab.name, true);
  } catch (error) {
    tab.log = true;
    tab.error = [error.message, action === 'commit' ? '请核实实际提交结果。' : '', transactionHint(tab)]
      .filter(Boolean)
      .join('\n');
  } finally {
    tab.action = null;
    renderTabs();
    if (tab === active) {
      syncToolbar();
      showResults(tab);
    }
  }
}
for (const action of ['begin', 'commit', 'rollback', 'auto'])
  $('tx-' + action).onclick = () => transaction(action);

function activate(tab) {
  setMax(null);
  if (active) active.state = editor.state;
  active = tab;
  renderTabs();
  $('empty-workspace').hidden = !!tab;
  $('toolbar').hidden = panes.hidden = $('editor-status').hidden = !tab;
  if (!tab) {
    clearDocument();
    showResults(null);
    nav.clearSelection();
    metadata();
    return;
  }
  openDocument(tab, () => {
    if (!tab.dirty) {
      tab.dirty = true;
      renderTabs();
    }
    syncToolbar();
  });
  nav.selectDb(tab.name, tab.object);
  metadata();
  showResults(tab);
  if (mobile.matches) main.classList.add('nav-hidden');
}

function open(name, title, sql = '', preview) {
  if (!nav.driver(name)) return toast('此连接不可用，请刷新数据库导航');
  if (preview !== undefined) {
    const existing = tabs.find(
      (t) =>
        t.name === name &&
        !busy(t) &&
        t.tx.state === 'auto' &&
        t.preview === preview &&
        (t === active ? editor.state : t.state).doc.toString() === sql,
    );
    if (existing) {
      activate(existing);
      if (!existing.loading) run(sql);
      return;
    }
  }
  const tab = {
    name,
    title,
    sql,
    preview,
    object: preview,
    search: '',
    log: false,
    page: 0,
    tx: new Transaction(api),
  };
  tabs.push(tab);
  activate(tab);
  if (preview !== undefined) run(sql);
  else editor.focus();
}
function newTab(name = nav.currentDb()) {
  if (!name) return toast('请先连接数据库');
  open(name, '查询 ' + ++counter);
}
$('new').onclick = $('add').onclick = $('empty-new').onclick = () => newTab();
$('tabs').onclick = (e) => {
  const btn = e.target.closest('button');
  if (!btn) return;
  if (btn.dataset.switch) return activate(tabs[btn.dataset.switch]);
  const index = Number(btn.dataset.close);
  const tab = tabs[index];
  if (busy(tab)) return toast('请等待操作完成');
  if (tab.tx.unresolved) return toast('请先提交或回滚该标签页的事务');
  const close = () => {
    tabs.splice(index, 1);
    if (active === tab) activate(tabs[index] ?? tabs[index - 1]);
    else renderTabs();
  };
  if (tab.dirty) form('关闭查询', '<p>将丢弃该标签页中未收藏的更改。</p>', close, '关闭');
  else close();
};

function changeDb(name) {
  if (!active) return newTab(name);
  if (busy(active)) return toast('请等待操作完成');
  if (active.tx.unresolved) return toast('请先提交或回滚当前事务');
  if (name !== active.name) {
    Object.assign(active, {
      name,
      result: null,
      error: null,
      object: null,
      preview: null,
      search: '',
      log: false,
    });
  }
  activate(active);
}
$('db').onchange = () => changeDb($('db').value);
nav.setup({
  open,
  metadata,
  isAdmin: () => user.admin,
  connectionsChanged,
  switch: changeDb,
  canDisconnect(name) {
    return !tabs.some((tab) => tab.name === name && (busy(tab) || tab.tx.unresolved));
  },
  insert(name, value) {
    if (!active) newTab(name);
    if (name !== active.name) return toast('请先切换至该数据库');
    editor.dispatch(editor.state.replaceSelection(value));
    editor.focus();
  },
});

function connectionsChanged() {
  const available = !!nav.currentDb();
  $('new').disabled = $('add').disabled = !available;
  $('empty-new').hidden = !available;
  $('empty-refresh').hidden = available;
  $('empty-title').textContent = available ? '没有打开的查询' : '暂无可用连接';
  $('empty-tip').textContent = available
    ? '在数据库导航中选择对象预览数据，或打开收藏的查询。'
    : '请联系管理员为账号或所在分组分配连接权限，授权后刷新连接。';
  renderSaved();
  if (!user.admin) {
    // A grant may have been revoked while tabs, results or history were open.
    for (const list of [tabs, history]) {
      for (let i = list.length - 1; i >= 0; i--) {
        if (!nav.driver(list[i].name)) list.splice(i, 1);
      }
    }
    if (active && !tabs.includes(active)) return activate(tabs[0]);
    renderTabs();
  }
  metadata();
}

let refreshingAccess = false;
window.addEventListener('ferrum:access-denied', async () => {
  if (!user || user.admin || refreshingAccess) return;
  refreshingAccess = true;
  try {
    await nav.refresh();
    toast('连接权限已变更，已刷新数据库导航');
  } catch (err) {
    toast(err.message);
  } finally {
    refreshingAccess = false;
  }
});

async function run(text = selection(), keepPage = false) {
  const tab = active;
  if (busy(tab) || !nav.driver(tab.name)) return;
  if (!tab.tx.canRun) return toast(transactionHint(tab));
  if (!text.trim()) return toast('请先输入查询内容');
  setMax(null);
  if (!keepPage) Object.assign(tab, { page: 0, sort: null, search: '' });
  Object.assign(tab, { loading: true, result: null, error: null, log: false, executed: text });
  syncToolbar();
  showResults(tab);
  try {
    tab.result = await tab.tx.query(tab.name, text, Number($('limit').value));
    if (
      !tab.tx.unresolved &&
      (!tab.result.columns.length || isCommand(nav.profile(tab.name)?.dialect))
    ) {
      nav.load(tab.name, true);
    }
  } catch (err) {
    tab.error = [err.message, transactionHint(tab)].filter(Boolean).join('\n');
    renderTabs();
    tab.log = true;
  } finally {
    tab.loading = false;
    if (prefs.history && nav.driver(tab.name)) {
      history.unshift({
        name: tab.name,
        sql: text,
        ok: !tab.error,
        time: new Date().toLocaleTimeString(),
      });
      if (history.length > 100) history.pop();
    }
    if (tab === active) {
      syncToolbar();
      showResults(tab);
    }
  }
}
onEdit((tab, reload) => {
  if (tab !== active) return;
  syncToolbar();
  if (reload) run(tab.sql, true);
});
$('run').onclick = () => run();
$('format').onclick = () => formatDocument(nav.profile(active.name)?.dialect);

function openSaved(item) {
  if (!nav.driver(item.name)) return toast('请先连接 ' + item.name);
  open(item.name, item.title || '历史查询', item.sql);
}

function renderSaved() {
  const visible = saved.map((s, i) => ({ s, i })).filter(({ s }) => nav.driver(s.name));
  $('saved-count').textContent = visible.length;
  $('saved-list').innerHTML =
    visible
      .map(
        ({ s, i }) => `<div class="saved-item">
    <button class="grow" data-open="${i}" title="${esc(s.name)}">${icon('FileCode2')}<span class="ellip">${esc(s.title)}</span></button>
    <button class="icon" title="移除收藏" data-remove="${i}">${icon('Trash2')}</button></div>`,
      )
      .join('') || '<div class="empty">暂无收藏</div>';
}
$('saved-list').onclick = (e) => {
  const btn = e.target.closest('button');
  if (!btn) return;
  if (btn.dataset.open) return openSaved(saved[btn.dataset.open]);
  const i = Number(btn.dataset.remove);
  form(
    '移除收藏',
    `<p>确定移除「${esc(saved[i].title)}」？</p>`,
    () => {
      saved.splice(i, 1);
      store(savedKey, saved);
      renderSaved();
      syncToolbar();
    },
    '移除',
  );
};
$('toggle-saved').onclick = () => ($('saved-list').hidden = !$('saved-list').hidden);
$('save').onclick = () => {
  const sql = editor.state.doc.toString();
  if (!sql.trim()) return toast('请先输入查询内容');
  form(
    '收藏查询',
    `<label class="field">查询名称<input name="title" value="${esc(active.title)}" maxlength="60" required autofocus></label>
    <p class="help">同一连接的同名收藏将被更新。查询内容保存在当前浏览器，请勿存入密码等敏感信息。</p>`,
    (data) => {
      const title = data.title.trim();
      if (!title) throw Error('请输入查询名称');
      const item = { title, sql, name: active.name };
      const idx = saved.findIndex((s) => s.name === item.name && s.title === title);
      if (idx >= 0) saved[idx] = item;
      else saved.unshift(item);
      store(savedKey, saved);
      Object.assign(active, { title, dirty: false });
      renderTabs();
      renderSaved();
      syncToolbar();
      toast('已收藏查询');
    },
    '保存',
  );
};
$('history').onclick = () => {
  dialog(
    '查询历史',
    history.length
      ? history
          .map(
            (h, i) => `<button class="history" data-id="${i}">
    <small><span class="${h.ok ? 'success' : 'error'}">${h.ok ? '成功' : '失败'}</span> · ${esc(h.name)} · ${esc(h.time)}</small>
    <code class="ellip">${esc(h.sql)}</code></button>`,
          )
          .join('') + '<div class="actions"><button id="clear" class="outline">清空历史</button></div>'
      : `<div class="empty">${prefs.history ? '本次会话暂无记录' : '查询历史已关闭'}</div>`,
    true,
  );
  $('modal')
    .querySelectorAll('.history')
    .forEach(
      (btn) =>
        (btn.onclick = () => {
          $('modal').close();
          openSaved(history[btn.dataset.id]);
        }),
    );
  if ($('clear'))
    $('clear').onclick = () => {
      history.length = 0;
      $('modal').close();
    };
};
$('help').onclick = () =>
  dialog(
    'FerrumDB · 使用帮助',
    `
  <p><b>连接数据库</b></p><p>${user.admin ? '使用「新建连接」添加数据库，在「账号管理」中为账号或分组分配连接。' : '导航仅列出已授权的连接。如需更多连接，请联系管理员。'}点击表、集合或键预览数据，展开表查看字段，点击右侧 ⋯ 查看定义或预览命令。</p>
  <p><b>执行查询</b></p><p>Ctrl / ⌘ + Enter 运行选中内容或全文。每次执行一条语句或命令，默认自动提交。写入前请核对连接并备份重要数据。</p>
  <p><b>非 SQL 命令</b></p><p>Redis 支持字符串数组，例如 <code>["GET","my key"]</code>。MongoDB 输入 JSON 文档，例如 <code>{"find":"users","limit":10}</code>。</p>
  <p><b>手动事务</b></p><p>支持事务的驱动提供「开始事务」按钮，仅当前标签页参与。每次运行一条 SELECT、INSERT、UPDATE 或 DELETE，完成后提交或回滚。执行出错或空闲 120 秒会回滚。非事务表的写入无法回滚。其他标签页、导航预览使用独立连接。</p>
  <p><b>快捷键</b></p><p>Ctrl / ⌘ + S 收藏查询，Alt + Shift + F 格式化，Ctrl + Space 自动补全，Esc 退出面板全屏。</p>
  <p><b>查询结果</b></p><p>点击列名排序，双击单元格查看完整内容。支持单元格编辑的驱动可在自动提交模式下双击表预览中的非主键字段进行修改，需要完整主键。筛选和导出适用于已返回的所有页。</p>`,
  );
function setMax(mode) {
  panes.classList.toggle('max-editor', mode === 'editor');
  panes.classList.toggle('max-results', mode === 'results');
  $('editor-max').innerHTML = icon(mode === 'editor' ? 'Minimize' : 'Maximize');
  $('result-max').innerHTML = icon(mode === 'results' ? 'Minimize' : 'Maximize');
}
$('editor-max').onclick = () => setMax(panes.classList.contains('max-editor') ? null : 'editor');
$('result-max').onclick = () => setMax(panes.classList.contains('max-results') ? null : 'results');

function drag(id, move) {
  const handle = $(id);
  handle.onpointerdown = (e) => {
    e.preventDefault();
    handle.setPointerCapture(e.pointerId);
    handle.onpointermove = move;
  };
  handle.onlostpointercapture = () => (handle.onpointermove = null);
}
drag('resize', (e) => {
  const rect = panes.getBoundingClientRect();
  const ratio = (e.clientY - rect.top) / rect.height;
  panes.style.setProperty('--size', Math.min(78, Math.max(12, ratio * 100)) + '%');
});
drag('nav-resize', (e) =>
  main.style.setProperty('--nav', Math.min(innerWidth * 0.42, Math.max(200, e.clientX)) + 'px'),
);
$('hide-nav').onclick = () => main.classList.add('nav-hidden');
$('show-nav').onclick = () => main.classList.remove('nav-hidden');
mobile.onchange = () => main.classList.toggle('nav-hidden', mobile.matches);
mobile.onchange();
$('workspace').addEventListener('pointerdown', () => {
  if (mobile.matches) main.classList.add('nav-hidden');
});
document.addEventListener('keydown', (e) => {
  if ($('modal').open || !active) return;
  if (e.key === 'Escape') setMax(null);
  if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
    e.preventDefault();
    run();
  }
  if ((e.ctrlKey || e.metaKey) && e.code === 'KeyS') {
    e.preventDefault();
    $('save').click();
  }
  if (e.altKey && e.shiftKey && e.code === 'KeyF') {
    e.preventDefault();
    $('format').click();
  }
});
const hasPending = () => tabs.some((t) => t.dirty || busy(t) || t.tx.unresolved);
window.addEventListener('beforeunload', (e) => {
  if (signedIn() && hasPending()) {
    e.preventDefault();
    e.returnValue = true;
  }
});

async function start() {
  user = await authenticate(hasPending);
  savedKey = 'saved.' + user.id;
  saved = read(savedKey, null);
  if (!saved) {
    // Only the built-in administrator inherits pre-authentication favorites.
    const previous = user.admin ? read('saved', null) : null;
    saved = previous ?? examples;
    if (previous && store(savedKey, saved)) localStorage.removeItem('ferrum.saved');
  }
  await nav.refresh();
  if (!nav.currentDb()) return activate(null);
  if (!nav.driver(demo)) return newTab();
  open(demo, '订单明细', orderQuery);
  active.object = 'orders';
  nav.selectDb(demo, 'orders');
  await run(orderQuery);
}
start().catch(
  (err) =>
    (dialog(
      '工作台加载失败',
      `<p class="error">${esc(err.message)}</p><button id="retry" class="primary">重新加载</button>`,
    ).querySelector('#retry').onclick = () => location.reload()),
);
