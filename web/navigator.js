import { $, esc, icon, form, dialog, api, toast } from './ui.js';
import { identifier, isCommand, objectKind, previewQuery } from './dialects.js';

const groups = [
  ['table', '表', 'Table2'],
  ['view', '视图', 'Eye'],
  ['index', '索引', 'ListOrdered'],
  ['trigger', '触发器', 'Zap'],
  ['key', '键', 'KeyRound'],
  ['collection', '集合', 'FileText'],
];
const tree = $('tree');
const expanded = new Set();
const cache = new Map();
const pending = new Map();
const errors = new Map();
let connections = [];
const drivers = new Map();
let revision = 0;
let callbacks;
let activeDb;
let selected;

export const driver = (name) => connections.find((c) => c.name === name)?.driver;
export const profile = (name) => drivers.get(driver(name));
export const objects = (name) => cache.get(name) || [];
export const loadError = (name) => errors.get(name);
export const currentDb = () => (driver(activeDb) ? activeDb : connections[0]?.name);
export function setup(actions) {
  callbacks = actions;
}

export async function refresh() {
  const current = ++revision;
  const [list, specs] = await Promise.all([api('connections'), drivers.size ? [] : api('drivers')]);
  if (revision !== current) return;
  for (const spec of specs) drivers.set(spec.driver, spec);
  connections = list;
  cache.clear();
  pending.clear();
  errors.clear();
  $('db').innerHTML = list.map((c) => `<option value="${esc(c.name)}">${esc(c.name)}</option>`).join('');
  if (activeDb) $('db').value = activeDb;
  callbacks.connectionsChanged();
  render();
  await Promise.all(
    list.filter((c) => expanded.has(c.name) || c.name === activeDb).map((c) => load(c.name)),
  );
  render();
}

export function selectDb(name, object) {
  activeDb = name;
  selected = object;
  $('db').value = name;
  expanded.add(name);
  expanded.add(name + '/' + objectKind(profile(name)?.dialect));
  if (driver(name)) load(name);
  render();
}

export function clearSelection() {
  selected = undefined;
  render();
}

// Leave backend workers free for queries, even with many expanded connections.
const queue = [];
let readers = 0;
async function readSchema(name) {
  if (readers >= 3) await new Promise((resolve) => queue.push(resolve));
  else readers++;
  try {
    return await api('schema', { name });
  } finally {
    if (queue.length) queue.shift()();
    else readers--;
  }
}

export async function load(name, force = false) {
  if (!driver(name)) return;
  if (pending.has(name) && !force) return;
  if (cache.has(name) && !force) return;
  errors.delete(name);
  const request = readSchema(name);
  pending.set(name, request);
  render();
  try {
    const data = await request;
    if (pending.get(name) === request) {
      cache.set(name, data);
      errors.delete(name);
    }
  } catch (err) {
    if (pending.get(name) === request) {
      errors.set(name, err.message);
      cache.delete(name);
    }
  } finally {
    if (pending.get(name) === request) {
      pending.delete(name);
      render();
      if (name === activeDb) callbacks.metadata();
    }
  }
}

function details(name, obj) {
  const command = isCommand(profile(name)?.dialect);
  const columns = obj.columns.length
    ? `<table><thead><tr><th>列名</th><th>类型</th><th>主键</th><th>可为空</th></tr></thead>
    <tbody>${obj.columns.map((c) => `<tr><td>${esc(c.name)}</td><td>${esc(c.data_type)}</td><td>${c.pk ? '是' : '否'}</td><td>${c.nullable ? '是' : '否'}</td></tr>`).join('')}</tbody></table>`
    : '';
  dialog(
    name + ' / ' + obj.name,
    `${columns}<pre>${esc(obj.ddl)}</pre>
    <div class="actions"><button id="open-ddl" class="outline">在编辑器中打开${command ? '命令' : '定义'}</button>
    ${command || ['table', 'view'].includes(obj.kind) ? '<button id="browse" class="primary">查看数据</button>' : ''}</div>`,
    true,
  );
  $('open-ddl').onclick = () => {
    $('modal').close();
    callbacks.open(name, obj.name + (command ? ' · 命令' : ' · DDL'), obj.ddl);
  };
  if ($('browse'))
    $('browse').onclick = () => {
      $('modal').close();
      preview(name, obj);
    };
}

function preview(name, obj) {
  if (!['table', 'view', 'key', 'collection'].includes(obj.kind)) return details(name, obj);
  const dialect = profile(name)?.dialect;
  if (!dialect) return toast('请刷新连接列表');
  callbacks.open(name, obj.name, previewQuery(dialect, obj), obj.name);
}

function render() {
  const search = $('search').value.toLowerCase().trim();
  const matches = (text) => text.toLowerCase().includes(search);
  const actions = [];
  const html = [];
  const bind = (fn) => actions.push(fn) - 1;
  function row(depth, label, symbol, cls, key, open, opts = {}) {
    const arrow = key
      ? `<button class="arrow" aria-label="展开或折叠 ${esc(label)}" aria-expanded="${!!open}" data-id="${bind(
          () => {
            if (expanded.has(key)) expanded.delete(key);
            else {
              expanded.add(key);
              if (!depth) load(key);
            }
            render();
          },
        )}">${icon(open ? 'ChevronDown' : 'ChevronRight')}</button>`
      : '<span class="arrow"></span>';
    const main = opts.click ? `data-id="${bind(opts.click)}"` : '';
    html.push(`<div class="row${opts.active ? ' selected' : ''}" style="--indent:${depth * 19 + 2}px">
      ${arrow}<button class="grow ${depth === 0 ? 'db-name' : ''}" title="${esc(opts.title || label)}" ${main}>
      ${icon(symbol, cls)}<span class="ellip">${esc(label)}</span>${opts.count != null ? `<small class="count">${opts.count}</small>` : ''}
      </button>${opts.type ? `<small class="type ellip">${esc(opts.type)}</small>` : ''}
      ${opts.more ? `<button class="details" title="${esc(opts.moreTitle || '查看结构与定义')} " data-id="${bind(opts.more)}">${icon('Ellipsis')}</button>` : ''}</div>`);
  }

  for (const { name, driver } of connections) {
    const dialect = profile(name)?.dialect;
    const open = !!search || expanded.has(name);
    const list = objects(name).filter(
      (t) => matches(name) || matches(t.name) || t.columns.some((c) => matches(c.name)),
    );
    if (search && !matches(name) && !list.length && !pending.has(name)) continue;
    row(0, name, 'Database', '', name, open, {
      type: driver,
      click: () => callbacks.switch(name),
      more: callbacks.isAdmin() && dialect !== 'sqlite' ? () => disconnect(name) : null,
      moreTitle: '断开连接',
    });
    if (!open) continue;
    if (errors.has(name)) {
      html.push(`<div class="empty error">${esc(errors.get(name))}</div>`);
      continue;
    }
    if (!cache.has(name)) {
      html.push('<div class="empty">读取中…</div>');
      continue;
    }
    for (const [kind, text, symbol] of groups) {
      if (isCommand(dialect) ? kind !== objectKind(dialect) : ['collection', 'key'].includes(kind))
        continue;
      const nodes = list.filter((t) => t.kind === kind);
      if (!nodes.length && (search || ['index', 'trigger'].includes(kind))) continue;
      const key = name + '/' + kind;
      const visible = !!search || expanded.has(key);
      row(1, text, visible ? 'FolderOpen' : 'Folder', 'folder', key, visible, {
        count: nodes.length,
        click: () => {
          if (visible) expanded.delete(key);
          else expanded.add(key);
          render();
        },
      });
      if (!visible) continue;
      for (const obj of nodes) {
        const id = obj.columns.length ? key + '/' + obj.name : null;
        const show = expanded.has(id) || (search && !matches(obj.name) && !matches(name));
        row(2, obj.name, symbol, 'object-' + kind, id, show, {
          moreTitle: isCommand(dialect) ? '查看预览命令' : '查看结构与定义',
          active: name === activeDb && obj.name === selected,
          click: () => preview(name, obj),
          more: () => details(name, obj),
        });
        if (show)
          for (const c of obj.columns) {
            row(3, c.name, c.pk ? 'KeyRound' : 'Columns3', c.pk ? 'pk' : 'object-column', null, false, {
              type: c.data_type,
              title: c.name + ' · ' + c.data_type + ' · 点击插入字段',
              click: () => callbacks.insert(name, identifier(c.name, dialect)),
            });
          }
      }
    }
  }
  tree.innerHTML =
    html.join('') ||
    `<div class="empty">${connections.length ? '没有匹配的对象' : '暂无可用连接'}</div>`;
  tree.onclick = (e) => {
    const btn = e.target.closest('button');
    if (btn?.dataset.id) actions[btn.dataset.id]();
  };
}

$('search').oninput = () => {
  if ($('search').value) connections.forEach((c) => load(c.name));
  render();
};
$('collapse').onclick = () => {
  expanded.clear();
  $('search').value = '';
  render();
};
$('refresh').onclick = async () => {
  try {
    await refresh();
    toast('已刷新数据库导航');
  } catch (err) {
    toast(err.message);
  }
};

function disconnect(name) {
  if (!callbacks.canDisconnect(name)) return toast('请先结束该连接上的事务并等待查询完成');
  form(
    '断开连接',
    `<p>从服务中移除 ${esc(name)} 的连接信息？不会删除数据库。</p>`,
    async () => {
      if (!callbacks.canDisconnect(name)) throw Error('请先结束事务并等待查询完成');
      await api('disconnect', { name });
      await refresh();
    },
    '断开',
  );
}

$('connect').onclick = () => {
  if (!callbacks.isAdmin()) return;
  if (!drivers.size) return toast('正在读取驱动列表');
  const el = form(
    '新建连接',
    `<label class="field">数据库类型<select id="engine" name="driver">
        ${[...drivers.keys()].map((name) => `<option value="${esc(name)}">${esc(name === 'Dameng' ? '达梦 DM8' : name)}</option>`).join('')}
      </select></label>
    <p class="help" id="driver-note"></p>
    <label class="field"><span id="name-label">数据库文件名</span>
      <input id="db-name" name="name" required maxlength="100" placeholder="my_database.db"></label>
    <fieldset id="local-options">
      <label class="field">导入已有文件（可选）<input type="file" id="file" accept=".db,.sqlite,.sqlite3"></label>
      <p class="help">留空将创建空库。导入会保存独立副本，最大 32 MB。请先关闭原数据库并合并 WAL 文件。</p>
    </fieldset>
    <fieldset id="remote-options" disabled hidden>
      <div class="pair"><label class="field">主机<input name="host" required value="localhost"></label>
      <label class="field">端口<input name="port" type="number" min="1" max="65535" required></label></div>
      <div class="pair">
        <label class="field"><span id="db-label"></span><input name="database" required></label>
        <label id="auth-source" class="field">认证库<input name="auth_source" placeholder="默认为 admin"></label>
      </div>
      <div class="pair"><label class="field">用户<input name="user" autocomplete="off"></label>
      <label class="field">密码<input name="password" type="password" autocomplete="off"></label></div>
      <label><input type="checkbox" name="tls" checked> 使用 TLS（仅本机可关闭）</label>
      <p class="help">连接信息仅保存在服务内存中，重启后需重新连接。</p>
    </fieldset>`,
    async (data) => {
      const file = $('file').files[0];
      const local = drivers.get(data.driver).dialect === 'sqlite';
      let name = data.name.trim();
      if (!name) throw Error('请填写连接名称');
      if (local && !/\.(db|sqlite3?)$/i.test(name)) name += '.db';
      if (local && file) {
        if (file.size > 32 * 1024 * 1024) throw Error('文件大小不能超过 32 MB');
        await api('import?name=' + encodeURIComponent(name), file);
      } else {
        if (!local) {
          data.host = data.host.trim();
          data.port = Number(data.port);
          data.tls = !!data.tls;
          if (!data.auth_source) delete data.auth_source;
        }
        await api('connect', { ...data, name });
      }
      $('search').value = '';
      await refresh();
      if (!el.isConnected || !$('modal').open) return;
      callbacks.open(name, '新建查询', '');
      toast('已连接 ' + name);
    },
    '连接',
  );
  const fields = el.elements;
  fields.driver.value = 'SQLite';
  fields.driver.onchange = () => {
    const { dialect, port, database, note, edit, transactions } = drivers.get(fields.driver.value);
    const local = dialect === 'sqlite';
    $('remote-options').disabled = $('remote-options').hidden = local;
    $('local-options').disabled = $('local-options').hidden = !local;
    $('name-label').textContent = local ? '数据库文件名' : '连接名称';
    $('db-name').placeholder = local ? 'my_database.db' : '例如 dev_db';
    $('db-name').value = '';
    $('file').value = '';
    $('driver-note').textContent = [
      note,
      transactions ? '支持手动事务' : '',
      edit ? '支持单元格编辑' : '',
    ]
      .filter(Boolean)
      .join(' · ');
    fields.host.value = 'localhost';
    fields.port.value = port;
    fields.user.required = !['mongodb', 'redis', 'clickhouse'].includes(dialect);
    fields.user.value = dialect === 'clickhouse' ? 'default' : '';
    fields.password.value = '';
    fields.tls.checked = true;
    $('auth-source').hidden = fields.auth_source.disabled = dialect !== 'mongodb';
    fields.auth_source.value = '';
    $('db-label').textContent =
      fields.driver.value === 'Dameng'
        ? '模式名'
        : { oracle: '服务名', redis: '数据库编号' }[dialect] || '数据库';
    fields.database.type = dialect === 'redis' ? 'number' : 'text';
    fields.database.min = 0;
    fields.database.value = database;
  };
  fields.driver.onchange();
  $('file').onchange = () => {
    if ($('file').files.length) $('db-name').value = $('file').files[0].name;
  };
};
