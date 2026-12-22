import { $, esc, icon, dialog, popup, toast, read, store, form, api } from './ui.js';
import { profile, objects } from './navigator.js';
import { isCommand, example } from './dialects.js';
import { cellText, filteredRows, serialize } from './data.js';

let tab;
let edited;
export function onEdit(handler) {
  edited = handler;
}
let rows = [];
let size = read('pageSize', 20);
const grid = $('grid');
const pager = $('pager');

export function showResults(current) {
  tab = current;
  if (!tab) {
    rows = [];
    grid.replaceChildren();
    pager.replaceChildren();
    $('filter').value = '';
    $('menu').hidden = true;
    return;
  }
  const { result, error, loading, log, search } = tab;
  $('filter').value = search;
  $('log-tab').classList.toggle('active', log);
  $('grid-tab').classList.toggle('active', !log);
  const available = !loading && !log && !!result?.columns.length;
  for (const id of ['copy', 'export', 'filter']) $(id).disabled = !available;
  pager.hidden = !available;
  grid.scrollTo(0, 0);
  if (loading) {
    grid.innerHTML = `<div class="empty">${icon('LoaderCircle', 'spin')}正在执行查询…</div>`;
  } else if (error) {
    grid.innerHTML = `<pre class="error">执行失败\n${esc(error)}</pre>`;
  } else if (!result) {
    const dialect = profile(tab.name)?.dialect;
    const hint = tab.tx.unresolved
      ? '手动事务仅作用于当前标签页，空闲 120 秒后自动回滚'
      : isCommand(dialect)
        ? '示例：' + example(dialect)
        : '输入 SQL';
    grid.innerHTML = `<div class="empty">${icon('SquareTerminal')}${esc(hint)}<small>按 Ctrl / ⌘ + Enter 运行</small></div>`;
  } else if (log || !result.columns.length) {
    const info = result.columns.length
      ? `返回 ${result.rows.length} 行${result.truncated ? '（已截断）' : ''}`
      : `影响 ${result.affected} 行`;
    grid.innerHTML = `<pre><b class="success">执行成功</b> · ${info} · ${result.elapsed_ms.toFixed(2)} ms\n\n${esc(tab.executed)}</pre>`;
  } else {
    draw();
  }
}

function type(value) {
  if (typeof value === 'number') return '<span class="dtype">123</span>';
  if (typeof value === 'string' && /^\d{4}-\d\d-\d\d(?:[ T]|$)/.test(value)) {
    return `<span class="dtype">${icon('CalendarDays')}</span>`;
  }
  return '<span class="dtype text">ABC</span>';
}

const statuses = new Map([
  ['已完成', 'success'],
  ['处理中', 'pending'],
  ['已发货', 'sent'],
  ['已取消', 'cancel'],
]);
function cell(value, name) {
  if (value === null) return '<span class="null">NULL</span>';
  if (name === 'status' && statuses.has(value))
    return `<span class="badge ${statuses.get(value)}">${esc(value)}</span>`;
  const str = cellText(value);
  return esc(str.length > 200 ? str.slice(0, 200) + '…' : str);
}

function draw() {
  const { columns, truncated, elapsed_ms } = tab.result;
  const { sort, search } = tab;
  rows = filteredRows(tab.result.rows, search, sort);
  const pages = Math.ceil(rows.length / size) || 1;
  tab.page = Math.min(tab.page, pages - 1);
  const start = tab.page * size;
  const pageRows = rows.slice(start, start + size);
  const header = columns
    .map((name, i) => {
      const sorted = sort?.index === i;
      const arrow = sorted ? (sort.direction > 0 ? 'ArrowUp' : 'ArrowDown') : 'ChevronsUpDown';
      const sample = pageRows.find((row) => row[i] != null)?.[i];
      return `<th><button data-col="${i}" title="排序 · ${esc(name)}">${type(sample)}<span class="ellip">${esc(name)}</span>
      ${icon(arrow, sorted ? 'sort sorted' : 'sort')}</button></th>`;
    })
    .join('');
  grid.innerHTML = `<table><thead><tr><th class="num">#</th>${header}</tr></thead><tbody>${pageRows
    .map(
      (row, r) =>
        `<tr data-row="${start + r}"><td class="num">${start + r + 1}</td>${row
          .map((v, i) => `<td data-index="${i}" title="双击查看或编辑">${cell(v, columns[i])}</td>`)
          .join('')}</tr>`,
    )
    .join('')}</tbody></table>${!rows.length ? '<div class="empty">没有匹配的记录</div>' : ''}`;
  grid.scrollTop = 0;
  const nav = (symbol, name, target) =>
    `<button class="icon" title="${name}" data-page="${target}" ${target < 0 || target >= pages || target === tab.page ? 'disabled' : ''}>${icon(symbol)}</button>`;
  pager.innerHTML = `${icon('CheckCircle2', 'success')}<strong>${rows.length} 行</strong>
    ${truncated ? '<span class="pending" title="达到行数或结果大小上限，请分批查询">已截断</span>' : ''}
    <i class="divider"></i><span class="optional">耗时</span> ${elapsed_ms.toFixed(2)} ms
    <div class="grow"></div><select aria-label="每页行数">${[10, 20, 50, 100]
      .map((n) => `<option value="${n}" ${n === size ? 'selected' : ''}>${n} 行 / 页</option>`)
      .join('')}</select>
    ${nav('ChevronsLeft', '首页', 0)}${nav('ChevronLeft', '上一页', tab.page - 1)}
    <strong>${tab.page + 1} / ${pages}</strong>
    ${nav('ChevronRight', '下一页', tab.page + 1)}${nav('ChevronsRight', '末页', pages - 1)}`;
}
grid.onclick = (e) => {
  grid.querySelector('.focus')?.classList.remove('focus');
  e.target.closest('td[data-index]')?.classList.add('focus');
  const btn = e.target.closest('[data-col]');
  if (!btn) return;
  const index = Number(btn.dataset.col);
  tab.sort =
    tab.sort?.index !== index
      ? { index, direction: 1 }
      : tab.sort.direction === 1
        ? { index, direction: -1 }
        : null;
  tab.page = 0;
  draw();
};
function editCell(row, i) {
  if (
    !tab.preview ||
    tab.executed !== tab.sql ||
    !profile(tab.name)?.edit ||
    tab.action ||
    tab.editing ||
    tab.tx.state !== 'auto'
  )
    return false;
  const table = objects(tab.name).find((obj) => obj.name === tab.preview && obj.kind === 'table');
  if (!table) return false;
  const column = table.columns.find((c) => c.name === tab.result.columns[i]);
  const pk = table.columns.filter((c) => c.pk);
  if (!column || column.pk || !pk.length || /blob|bytea|binary/i.test(column.data_type)) return false;
  const key = Object.fromEntries(pk.map((c) => [c.name, row[tab.result.columns.indexOf(c.name)]]));
  if (Object.values(key).some((v) => v == null)) return false;
  const original = row[i];
  const current = tab;
  const formEl = form(
    '编辑单元格',
    `
    <p>${esc(table.name)} · ${esc(
      Object.entries(key)
        .map(([k, v]) => k + ' = ' + v)
        .join(', '),
    )}</p>
    <label class="field">${esc(column.name)} · ${esc(column.data_type)}
      <textarea name="value" rows="4" autofocus></textarea></label>
    ${column.nullable ? '<label><input name="isNull" type="checkbox"> 设为 NULL</label>' : ''}
    <p class="help">保存将直接更新该记录。如果原值已改变，请刷新数据再试。</p>`,
    async (data) => {
      const edit = {
        table: table.name,
        column: column.name,
        key,
        original,
        value: data.isNull ? null : data.value,
      };
      current.editing = true;
      edited(current, false);
      let saved = false;
      try {
        await api('cell', { name: current.name, edit });
        saved = true;
        toast('已保存修改');
      } finally {
        current.editing = false;
        edited(current, saved);
      }
    },
    '保存修改',
  );
  const input = formEl.elements.value;
  input.value = original ?? '';
  if (column.nullable) {
    const checkbox = formEl.elements.isNull;
    input.disabled = checkbox.checked = original === null;
    checkbox.onchange = () => (input.disabled = checkbox.checked);
  }
  return true;
}
grid.ondblclick = (e) => {
  const td = e.target.closest('[data-index]');
  if (!td) return;
  const i = Number(td.dataset.index);
  const row = rows[td.parentElement.dataset.row];
  if (editCell(row, i)) return;
  const value = cellText(row[i] ?? 'NULL');
  dialog(
    tab.result.columns[i],
    `<pre>${esc(value)}</pre>
    <div class="actions"><button class="primary" id="copy-cell">复制值</button></div>`,
    true,
  );
  $('copy-cell').onclick = () => copy(value).then(() => $('modal').close());
};
pager.onclick = (e) => {
  const btn = e.target.closest('button');
  if (btn) {
    tab.page = Number(btn.dataset.page);
    draw();
  }
};
pager.onchange = (e) => {
  size = Number(e.target.value);
  store('pageSize', size);
  tab.page = 0;
  draw();
};
$('filter').oninput = (e) => {
  tab.search = e.target.value;
  tab.page = 0;
  draw();
};
$('grid-tab').onclick = () => {
  tab.log = false;
  showResults(tab);
};
$('log-tab').onclick = () => {
  tab.log = true;
  showResults(tab);
};

async function copy(text) {
  try {
    await navigator.clipboard.writeText(String(text));
    toast('已复制到剪贴板');
  } catch {
    toast('无法访问剪贴板，请检查浏览器权限');
  }
}
$('copy').onclick = () => copy(serialize(tab.result.columns, rows, 'tsv'));
function download(format) {
  const data = serialize(tab.result.columns, rows, format);
  const a = document.createElement('a');
  a.href = URL.createObjectURL(
    new Blob([data], { type: format === 'csv' ? 'text/csv;charset=utf-8' : 'application/json' }),
  );
  a.download = tab.title + '.' + format;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 10000);
}
$('export').onclick = () =>
  popup($('export'), {
    '导出 CSV': () => download('csv'),
    '导出 JSON': () => download('json'),
  });
