import assert from 'node:assert/strict';
import test from 'node:test';
import { cellText, filteredRows, serialize } from '../data.js';
import { formatQuery, identifier, objectKind, previewQuery } from '../dialects.js';

test('SQL previews quote one identifier and use the driver row limit syntax', () => {
  const examples = [
    ['sqlite', 'a."b', 'SELECT *\nFROM "a.""b"\nLIMIT 500;'],
    ['postgresql', 'a."b', 'SELECT *\nFROM "a.""b"\nLIMIT 500;'],
    ['mysql', 'a.`b', 'SELECT *\nFROM `a.``b`\nLIMIT 500;'],
    ['clickhouse', 'a\\.`b', 'SELECT *\nFROM `a\\\\.\\`b`\nLIMIT 500;'],
    ['tsql', 'a.]b', 'SELECT TOP (500) *\nFROM [a.]]b];'],
    ['oracle', 'a."b', 'SELECT *\nFROM "a.""b"\nWHERE ROWNUM <= 500'],
  ];
  for (const [dialect, name, query] of examples) {
    assert.equal(objectKind(dialect), 'table');
    assert.equal(previewQuery(dialect, { name }), query, dialect);
    assert.match(formatQuery('select 1 from t', dialect), /^SELECT\s+1\s+FROM\s+t$/);
  }
});

test('Redis and MongoDB browsers use the driver read commands verbatim', () => {
  const name = 'a key with "quotes" and \n';
  for (const [dialect, kind, command] of [
    ['redis', 'key', ['LRANGE', name, '0', '99']],
    ['mongodb', 'collection', { find: name, limit: 100 }],
  ]) {
    assert.equal(objectKind(dialect), kind);
    assert.equal(JSON.parse(identifier(name, dialect)), name);
    const ddl = JSON.stringify(command);
    assert.equal(previewQuery(dialect, { name, ddl }), ddl);
    assert.deepEqual(JSON.parse(formatQuery(ddl, dialect)), command);
  }
});

test('formatting preserves numeric tokens, Redis plain text, and reports invalid JSON', () => {
  const cmd = '{"find":"orders","filter":{"id":9223372036854775807,"n":1.2100}}';
  const formatted = formatQuery(cmd, 'mongodb');
  assert.match(formatted, /9223372036854775807/);
  assert.match(formatted, /1\.2100/);
  assert.equal(formatQuery('GET key', 'redis'), 'GET key');
  assert.throws(() => formatQuery('{"find":', 'mongodb'), SyntaxError);
  assert.throws(() => formatQuery('["GET",]', 'redis'), SyntaxError);
});

test('nested values stay searchable and survive JSON and spreadsheet exports', () => {
  const doc = { tags: ['Hello', '你好'], meta: { id: 7 } };
  const rows = [[doc], [null], [['other']]];
  assert.equal(cellText(doc), JSON.stringify(doc));
  assert.deepEqual(filteredRows(rows, 'hello'), [[doc]]);
  assert.deepEqual(filteredRows(rows, '"id":7'), [[doc]]);
  assert.deepEqual(filteredRows(rows, 'other'), [[['other']]]);
  assert.deepEqual(JSON.parse(serialize(['value'], [[doc]], 'json')), [{ value: doc }]);
  for (const format of ['csv', 'tsv']) {
    assert.ok(
      serialize(['value'], [[doc]], format).endsWith(
        '"{""tags"":[""Hello"",""你好""],""meta"":{""id"":7}}"',
      ),
    );
  }
});
