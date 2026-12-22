const collator = new Intl.Collator('zh-CN', { numeric: true, sensitivity: 'accent' });

export function cellText(value) {
  return value !== null && typeof value === 'object' ? JSON.stringify(value) : String(value);
}

export function filteredRows(rows, search = '', sort = null) {
  const term = search.toLowerCase();
  const result = term
    ? rows.filter((row) => row.some((v) => cellText(v).toLowerCase().includes(term)))
    : rows.slice();
  if (!sort) return result;

  const { index, direction } = sort;
  return result.sort((a, b) => {
    const x = a[index],
      y = b[index];
    if (x === y) return 0;
    if (x === null || y === null) return x === null ? 1 : -1;
    if (typeof x === 'number' && typeof y === 'number') return (x - y) * direction;
    if (typeof x === 'number' || typeof y === 'number')
      return typeof x === 'number' ? -direction : direction;
    return collator.compare(cellText(x), cellText(y)) * direction;
  });
}

// Preserve actual column names even when a query already has a suffix like id_2.
function uniqueKeys(columns) {
  const reserved = new Set(columns);
  const counts = new Map();
  return columns.map((name) => {
    let n = counts.get(name) ?? 0;
    let key = name;
    if (n) {
      do {
        key = `${name}_${++n}`;
      } while (reserved.has(key));
    }
    counts.set(name, n || 1);
    return key;
  });
}

function spreadsheetCell(value, delimiter) {
  let text = cellText(value ?? '');
  // Quoting alone does not stop a spreadsheet from evaluating a formula.
  if (typeof value === 'string' && /^\s*[=+@\-＝＋＠－\t\r\n]/u.test(text)) text = "'" + text;
  if (text.includes(delimiter) || /["\r\n]/.test(text)) {
    return '"' + text.replaceAll('"', '""') + '"';
  }
  return text;
}

export function serialize(columns, rows, format) {
  if (format === 'json') {
    const keys = uniqueKeys(columns);
    return JSON.stringify(
      rows.map((row) => Object.fromEntries(keys.map((key, i) => [key, row[i]]))),
      null,
      2,
    );
  }
  if (format !== 'csv' && format !== 'tsv') throw new RangeError('不支持的导出格式');
  const csv = format === 'csv';
  const delimiter = csv ? ',' : '\t';
  const line = (row) => row.map((v) => spreadsheetCell(v, delimiter)).join(delimiter);
  return (csv ? '\uFEFF' : '') + [columns, ...rows].map(line).join(csv ? '\r\n' : '\n');
}
