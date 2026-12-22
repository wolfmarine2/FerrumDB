import { $, api, dialog, esc, icon } from './ui.js';

const label = (item) => item.username ?? item.name;
const list = (names, empty) => esc(names.join('、') || empty);

function directory(data, users) {
  const records = users ? data.users : data.groups;
  const kind = users ? '账号' : '分组';
  const rows = records.map((item) => {
    const symbol = item.admin ? 'ShieldCheck' : users ? 'UserRound' : 'Users';
    const detail = item.admin
      ? '超级管理员'
      : users
        ? list(data.groups.filter((g) => item.groups.includes(g.id)).map(label), '未加入分组')
        : `${data.users.filter((u) => u.groups.includes(item.id)).length} 个成员`;
    const grants = item.admin ? '全部连接' : list(users ? item.effective : item.connections, '暂无连接');
    const actions = item.admin
      ? ''
      : `<button data-edit="${item.id}" title="编辑${kind}">${icon('Pencil')}编辑</button>
         <button data-delete="${item.id}" class="icon" title="删除${kind}" aria-label="删除${kind}">${icon('Trash2')}</button>`;
    return `<div class="admin-row">
      <div class="admin-identity">${icon(symbol)}<div class="grow">
        <strong>${esc(label(item))}</strong><small>${detail}</small>
      </div></div>
      <div class="admin-grants">${icon('Database')}<span>${grants}</span></div>
      <div class="admin-buttons">${actions}</div>
    </div>`;
  });
  return `<div class="admin-tabs">
    <button id="admin-users" aria-pressed="${users}">${icon('UserRound')}账号 <span>${data.users.length}</span></button>
    <button id="admin-groups" aria-pressed="${!users}">${icon('Users')}分组 <span>${data.groups.length}</span></button>
    <div class="grow"></div>
    <button class="primary" id="admin-create">${icon('Plus')}新建${kind}</button>
  </div>
  <p class="help">${users ? '账号可使用直接授权的连接，以及所属分组授权的全部连接。' : '在账号编辑页添加或移除成员。分组的连接权限对所有成员生效。'}</p>
  <div class="admin-list">${rows.join('') || '<div class="empty">暂无分组</div>'}</div>`;
}

function choices(title, name, items, selected) {
  const options = items.map((item) => {
    const value = name === 'groups' ? item.id : item.name;
    return `<label>
      <input type="checkbox" name="${name}" value="${esc(value)}" ${selected.includes(value) ? 'checked' : ''}>
      <span class="grow">${esc(item.name)}</span>
      ${item.driver ? `<small>${esc(item.driver)}</small><small class="inherited" hidden>分组已授权</small>` : ''}
    </label>`;
  });
  return `<fieldset class="admin-choices"><legend>${title}</legend>
    <div>${options.join('') || '<div class="empty">暂无可用连接</div>'}</div>
  </fieldset>`;
}

function fields(data, users, item) {
  const grants = choices(
    users ? '直接授权连接' : '授权连接',
    'connections',
    data.connections,
    item?.connections ?? [],
  );
  if (!users) {
    return `<label class="field">分组名称
      <input name="name" required maxlength="64" placeholder="例如 数据分析组" value="${esc(item?.name ?? '')}">
    </label>${grants}
    <p class="help">成员可使用所选连接执行查询和写入操作，实际权限由数据库账号决定。</p>`;
  }
  const groups = data.groups.length
    ? choices('所属分组', 'groups', data.groups, item?.groups ?? [])
    : '<p class="help">暂无分组。可以先直接授权，稍后再创建分组。</p>';
  return `<div class="pair">
    <label class="field">账号
      <input name="username" required maxlength="64" autocomplete="off" placeholder="字母、数字、中文或 . _ -"
        value="${esc(item?.username ?? '')}" ${item ? 'readonly' : ''}>
    </label>
    <label class="field">${item ? '重置密码' : '初始密码'}
      <input name="password" type="password" autocomplete="new-password" minlength="8" ${item ? '' : 'required'}
        placeholder="${item ? '留空则保留原密码' : '至少 8 个字符'}">
    </label>
  </div>${groups}${grants}
  <p class="help">勾选即直接授权，退出分组后仍可使用。分组已授权的连接无需重复勾选。</p>`;
}

function deletion(users, item) {
  const note = users
    ? '该账号的登录会话和连接授权将失效。'
    : '成员将失去此分组授予的权限，保留直接授权及其他分组授予的权限。';
  return `<p>确定删除${users ? '账号' : '分组'}「<strong>${esc(label(item))}</strong>」？</p>
    <p class="help">${note}此操作不会删除数据库。</p>`;
}

export async function openAdmin() {
  const modal = dialog('账号与权限', '<div id="admin-panel">正在加载…</div>', true);
  const panel = $('admin-panel');
  const title = modal.querySelector('.dialog-title strong');
  let data;

  function showList(users = true) {
    title.textContent = '账号与权限';
    panel.innerHTML = directory(data, users);
    $('admin-users').onclick = () => showList(true);
    $('admin-groups').onclick = () => showList(false);
    $('admin-create').onclick = () => edit(users);
    const items = users ? data.users : data.groups;
    panel.querySelectorAll('[data-edit], [data-delete]').forEach((button) => {
      button.onclick = () => {
        const id = Number(button.dataset.edit ?? button.dataset.delete);
        edit(
          users,
          items.find((item) => item.id === id),
          button.hasAttribute('data-delete'),
        );
      };
    });
    modal.scrollTop = 0;
  }

  function edit(users, item, remove = false) {
    const action = remove ? 'delete' : item ? 'update' : 'create';
    title.textContent = (remove ? '删除' : item ? '编辑' : '新建') + (users ? '账号' : '分组');
    panel.innerHTML = `<form id="admin-form">
      ${remove ? deletion(users, item) : fields(data, users, item)}
      <div class="error" role="alert"></div>
      <div class="actions">
        <button type="button" class="outline">取消</button>
        <button type="submit" class="primary">${remove ? '确认删除' : '保存'}</button>
      </div>
    </form>`;
    const form = $('admin-form');
    const cancel = form.querySelector('button[type=button]');
    const submit = form.querySelector('button[type=submit]');
    cancel.onclick = () => showList(users);
    if (remove) submit.classList.add('danger');
    if (users && !remove) {
      const inherited = () => {
        const selected = new FormData(form).getAll('groups').map(Number);
        const grants = new Set(
          data.groups.filter((g) => selected.includes(g.id)).flatMap((g) => g.connections),
        );
        form.querySelectorAll('input[name=connections]').forEach((box) => {
          box.parentElement.querySelector('.inherited').hidden = !grants.has(box.value);
        });
      };
      inherited();
      form.onchange = (event) => {
        if (event.target.name === 'groups') inherited();
      };
    }
    modal.scrollTop = 0;
    (remove ? cancel : form.querySelector('input:not([readonly])')).focus();
    form.onsubmit = async (event) => {
      event.preventDefault();
      if (submit.disabled) return;
      const values = new FormData(form);
      const payload = { action: action + (users ? '_user' : '_group'), id: item?.id };
      if (!remove) {
        payload.connections = values.getAll('connections');
        if (users) {
          if (!item) payload.username = values.get('username').trim();
          if (values.get('password')) payload.password = values.get('password');
          payload.groups = values.getAll('groups').map(Number);
        } else payload.name = values.get('name').trim();
      }
      const error = form.querySelector('.error');
      error.textContent = '';
      cancel.disabled = submit.disabled = true;
      try {
        data = await api('admin', payload);
        if (form.isConnected && modal.open) showList(users);
      } catch (err) {
        error.textContent = err.message;
        cancel.disabled = submit.disabled = false;
      }
    };
  }

  try {
    data = await api('admin');
    if (panel.isConnected && modal.open) showList();
  } catch (err) {
    panel.className = 'error';
    panel.textContent = err.message;
  }
}
