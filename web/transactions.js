// One state per tab. Never drop the transaction ID on an ambiguous failure:
// a new unscoped request could otherwise commit a write on a fresh connection.
export class Transaction {
  constructor(send) {
    this.send = send;
    this.state = 'auto';
    this.id = undefined;
  }

  get canRun() {
    return this.state === 'auto' || this.state === 'active';
  }

  get unresolved() {
    return !!this.id;
  }

  fail(error) {
    if (error.transactionClosed || !this.id) {
      this.state = 'closed';
      this.id = undefined;
    } else {
      this.state = 'unknown';
    }
  }

  async action(name, action) {
    if (action === 'auto' && this.state === 'closed') {
      this.state = 'auto';
      return;
    }
    const begin = action === 'begin';
    if (
      !(
        (begin && !this.id) ||
        (action === 'commit' && this.state === 'active') ||
        (action === 'rollback' && this.id)
      )
    )
      throw Error('事务操作不可用');
    try {
      const response = await this.send('transaction', { name, action, id: this.id });
      if (begin && !response?.id) throw Error('服务未返回事务编号');
      this.id = begin ? response.id : undefined;
      this.state = begin ? 'active' : 'auto';
    } catch (error) {
      this.fail(error);
      throw error;
    }
  }

  async query(name, sql, limit) {
    if (!this.canRun) throw Error('请先处理事务状态');
    try {
      return await this.send('query', { name, sql, limit, transaction: this.id });
    } catch (error) {
      if (this.id) this.fail(error);
      throw error;
    }
  }
}
