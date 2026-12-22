import { EditorView, basicSetup } from 'codemirror';
import { EditorState, Compartment } from '@codemirror/state';
import { keymap, placeholder } from '@codemirror/view';
import { indentWithTab } from '@codemirror/commands';
import { sql, SQLite, PostgreSQL, MySQL, MSSQL, PLSQL, StandardSQL } from '@codemirror/lang-sql';
import { HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { tags } from '@lezer/highlight';
import { json } from '@codemirror/lang-json';
import { isCommand, example, formatQuery } from './dialects.js';
import { $, toast } from './ui.js';

const language = new Compartment();
const colors = HighlightStyle.define([
  { tag: tags.keyword, color: 'var(--key)', fontWeight: '600' },
  { tag: tags.string, color: 'var(--literal)' },
  { tag: tags.number, color: 'var(--code-number)' },
  { tag: [tags.name, tags.operator, tags.punctuation], color: 'var(--name)' },
  { tag: tags.comment, color: 'var(--comment)' },
  { tag: [tags.typeName, tags.standard(tags.name)], color: 'var(--purple)' },
]);
export const editor = new EditorView({ parent: $('editor') });

function position(state) {
  const pos = state.selection.main.head;
  const line = state.doc.lineAt(pos);
  $('position').textContent = `行 ${line.number}，列 ${pos - line.from + 1}`;
}

export function openDocument(tab, changed) {
  const extensions = [
    basicSetup,
    language.of([]),
    syntaxHighlighting(colors),
    keymap.of([indentWithTab]),
    EditorView.updateListener.of((update) => {
      if (update.docChanged) changed();
      if (update.docChanged || update.selectionSet) position(update.state);
    }),
  ];
  editor.setState(tab.state || EditorState.create({ doc: tab.sql, extensions }));
  position(editor.state);
}

export function clearDocument() {
  // A pending completion timer can still read its state field after revocation.
  editor.setState(EditorState.create({ extensions: [basicSetup] }));
  $('position').textContent = '';
}

export function configure(name, objects) {
  const schema = Object.fromEntries(
    objects.filter((t) => t.columns.length).map((t) => [t.name, t.columns.map((c) => c.name)]),
  );
  const dialect =
    { sqlite: SQLite, postgresql: PostgreSQL, mysql: MySQL, tsql: MSSQL, oracle: PLSQL }[name] ||
    StandardSQL;
  const support = isCommand(name) ? json() : sql({ dialect, schema, upperCaseKeywords: true });
  const hint = isCommand(name) ? '输入 JSON 命令，例如 ' + example(name) : '输入 SQL 语句…';
  editor.dispatch({ effects: language.reconfigure([support, placeholder(hint)]) });
}

export function selection() {
  const { from, to } = editor.state.selection.main;
  return from === to ? editor.state.doc.toString() : editor.state.sliceDoc(from, to);
}

export function formatDocument(dialect) {
  try {
    const insert = formatQuery(selection(), dialect);
    const { from, to, empty } = editor.state.selection.main;
    editor.dispatch({
      changes: { from: empty ? 0 : from, to: empty ? editor.state.doc.length : to, insert },
    });
    editor.focus();
  } catch (e) {
    toast('格式化失败：' + e.message);
  }
}
