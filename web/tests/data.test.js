import { identifier } from '../dialects.js';
import test from 'node:test';
import assert from 'node:assert/strict';
import { filteredRows, serialize } from '../data.js';

test('filter matches any cell without altering source rows or scalar types', () => {
  const rows = [
    ['Alice', 42],
    ['小李', null],
    ['ALICIA', false],
  ];
  assert.notEqual(filteredRows(rows), rows);
  assert.deepEqual(filteredRows(rows, 'ali'), [rows[0], rows[2]]);
  assert.deepEqual(filteredRows(rows, '李'), [rows[1]]);
  assert.deepEqual(filteredRows(rows, '42'), [rows[0]]);
  assert.deepEqual(filteredRows(rows, 'NULL'), [rows[1]]);
});

test('sorting is stable, natural and keeps nulls last', () => {
  const rows = [
    ['单10', -2],
    ['单2', 3.2],
    ['单1', null],
    ['单3', 3.2],
  ];
  const [a, b, c, d] = rows;
  assert.deepEqual(filteredRows(rows, '', { index: 0, direction: 1 }), [c, b, d, a]);
  assert.deepEqual(filteredRows(rows, '', { index: 1, direction: -1 }), [b, d, a, c]);
  assert.deepEqual(filteredRows(rows, '单', { index: 1, direction: 1 }), [a, b, d, c]);
  assert.deepEqual(rows, [a, b, c, d]);
});

test('JSON preserves reserved names, duplicate columns, types and unsafe integer strings', () => {
  const keys = ['id', 'id', 'id_2', '__proto__', 'id'];
  const row = ['9007199254740993', 2, true, 'literal', null];
  const [obj] = JSON.parse(serialize(keys, [row], 'json'));
  assert.deepEqual(Object.keys(obj), ['id', 'id_3', 'id_2', '__proto__', 'id_4']);
  assert.deepEqual(Object.values(obj), row);
});

test('CSV escapes delimiters, quotes and line breaks, protects headers and text', () => {
  const csv = serialize(
    ['=cmd', '数量', '备注'],
    [
      ['  +SUM(A1)', -2, 'a,"b"\nc'],
      ['@x', null, '-1'],
    ],
    'csv',
  );
  assert.equal(csv, '\uFEFF\'=cmd,数量,备注\r\n\'  +SUM(A1),-2,"a,""b""\nc"\r\n\'@x,,\'-1');
});

test('TSV includes headers without BOM and protects spreadsheet cells', () => {
  const tsv = serialize(
    ['a', 'b'],
    [
      ['x\ty', '＝1+1'],
      [false, '=A1'],
    ],
    'tsv',
  );
  assert.equal(tsv, 'a\tb\n"x\ty"\t\'＝1+1\nfalse\t\'=A1');
  assert.throws(() => serialize([], [], 'xml'), RangeError);
});

test('SQL identifiers retain dots and escape embedded double quotes', () => {
  assert.equal(identifier('a."b";DROP TABLE t'), '"a.""b"";DROP TABLE t"');
});
