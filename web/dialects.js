import { format as formatSql } from 'sql-formatter';
import { applyEdits, format as formatJson } from 'jsonc-parser';

export function isCommand(dialect) {
  return dialect === 'mongodb' || dialect === 'redis';
}

export function objectKind(dialect) {
  if (dialect === 'mongodb') return 'collection';
  if (dialect === 'redis') return 'key';
  return 'table';
}

export function example(dialect) {
  if (dialect === 'redis') return '["PING"]';
  if (dialect === 'mongodb') return '{"ping": 1}';
  return dialect === 'oracle' ? 'SELECT 1 FROM dual' : 'SELECT 1';
}

export function identifier(name, dialect) {
  switch (dialect) {
    case 'mysql':
      return '`' + name.replaceAll('`', '``') + '`';
    case 'clickhouse':
      return '`' + name.replaceAll('\\', '\\\\').replaceAll('`', '\\`') + '`';
    case 'tsql':
      return '[' + name.replaceAll(']', ']]') + ']';
    case 'redis':
    case 'mongodb':
      return JSON.stringify(name);
    default:
      return '"' + name.replaceAll('"', '""') + '"';
  }
}

export function previewQuery(dialect, obj) {
  // The driver emits a bounded JSON read command according to the actual key type.
  if (isCommand(dialect)) return obj.ddl;
  const table = identifier(obj.name, dialect);
  if (dialect === 'tsql') return `SELECT TOP (500) *\nFROM ${table};`;
  if (dialect === 'oracle') return `SELECT *\nFROM ${table}\nWHERE ROWNUM <= 500`;
  return `SELECT *\nFROM ${table}\nLIMIT 500;`;
}

export function formatQuery(text, dialect) {
  if (isCommand(dialect)) {
    // Only validate via JSON.parse. Re-serializing numbers can change 64-bit IDs.
    if (dialect === 'redis' && !text.trimStart().startsWith('[')) return text;
    JSON.parse(text);
    return applyEdits(text, formatJson(text, undefined, { tabSize: 2, insertSpaces: true }));
  }
  const language = dialect === 'oracle' ? 'plsql' : dialect || 'sql';
  return formatSql(text, { language, keywordCase: 'upper' });
}
