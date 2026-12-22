import test from 'node:test';
import assert from 'node:assert/strict';
import { Transaction } from '../transactions.js';

test('each tab uses its own transaction ID and sends no ID after commit', async () => {
  const requests = [];
  let counter = 0;
  const send = async (path, data) => {
    requests.push([path, JSON.parse(JSON.stringify(data))]);
    if (data.action === 'begin') return { id: 'tx-' + ++counter };
    return { transaction_closed: true };
  };
  const a = new Transaction(send);
  const b = new Transaction(send);
  await a.action('db', 'begin');
  await b.action('db', 'begin');
  await a.query('db', 'SELECT 1', 5);
  await b.query('db', 'SELECT 2', 5);
  await a.action('db', 'commit');
  await a.query('db', 'SELECT 3', 5);
  assert.equal(b.unresolved, true);
  await b.action('db', 'rollback');
  assert.deepEqual(requests, [
    ['transaction', { name: 'db', action: 'begin' }],
    ['transaction', { name: 'db', action: 'begin' }],
    ['query', { name: 'db', sql: 'SELECT 1', limit: 5, transaction: 'tx-1' }],
    ['query', { name: 'db', sql: 'SELECT 2', limit: 5, transaction: 'tx-2' }],
    ['transaction', { name: 'db', action: 'commit', id: 'tx-1' }],
    ['query', { name: 'db', sql: 'SELECT 3', limit: 5 }],
    ['transaction', { name: 'db', action: 'rollback', id: 'tx-2' }],
  ]);
});

test('expired or aborted transactions block queries until explicitly resumed', async () => {
  let calls = 0;
  const session = new Transaction(async (path) => {
    calls++;
    if (path === 'query') throw Object.assign(Error('closed'), { transactionClosed: true });
    return { id: 'abc' };
  });
  await session.action('db', 'begin');
  await assert.rejects(session.query('db', 'SELECT 1', 1), /closed/);
  assert.equal(session.canRun, false);
  assert.equal(session.unresolved, false);
  await assert.rejects(session.query('db', 'UPDATE notes SET label=1', 1));
  assert.equal(calls, 2);
  await session.action('db', 'auto');
  assert.equal(session.canRun, true);
  assert.equal(session.id, undefined);
});

test('failed commit response retains transaction ID for explicit rollback only', async () => {
  let calls = 0;
  const session = new Transaction(async (_path, data) => {
    calls++;
    if (data.action === 'begin') return { id: 'abc' };
    if (data.action === 'commit') throw Error('network down');
    assert.deepEqual(data, { name: 'db', action: 'rollback', id: 'abc' });
    return { transaction_closed: true };
  });
  await session.action('db', 'begin');
  await assert.rejects(session.action('db', 'commit'), /network down/);
  assert.equal(session.unresolved, true);
  assert.equal(session.canRun, false);
  for (const action of ['auto', 'commit', 'begin']) await assert.rejects(session.action('db', action));
  await assert.rejects(session.query('db', 'SELECT 1', 1));
  await session.action('db', 'rollback');
  assert.equal(calls, 3);
  assert.equal(session.unresolved, false);
  assert.equal(session.canRun, true);
});
