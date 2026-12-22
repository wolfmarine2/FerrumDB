# 驱动开发与验证

[返回使用指南和支持表](../README.md)

## 从请求到驱动

`src/api.rs` 完成请求校验并把同步数据库操作交给阻塞线程池。`src/catalog.rs` 根据连接名解析出 `Database`，其中保存数据库类型和 `Arc<dyn DatabaseDriver>`。远程连接通过 `Remote::open` 构建并验证驱动，验证成功后才写入内存目录。SQLite 直接从数据目录解析文件。

[驱动接口与注册表](../src/drivers/mod.rs) 定义以下约定。

| 方法 | 实现要求 |
| --- | --- |
| `connect()` | 验证配置、网络连接和登录。尽量独立于完整元数据扫描，避免大库或目录权限问题阻塞查询 |
| `schema()` | 返回 `Vec<DbObject>`。关系型对象要给出列顺序、类型、可空性和主键。键与集合返回对应的只读预览命令 |
| `execute(statement, limit)` | 执行单条 SQL 或原生命令。统一返回 `columns`、`rows`、`affected` 和 `truncated`，列顺序与每行保持一致 |
| `begin()` | 支持手动事务的驱动返回拥有独立连接的 `Box<dyn Transaction>`。其余驱动使用默认的明确失败行为 |
| `update_cell(edit)` | 校验表、完整主键及原值，用绑定参数更新一行。发生冲突、精度丢失、影响多行时中止更新。不可用时使用默认行为 |

`Transaction::execute` 始终复用同一个底层会话。`finish(self: Box<Self>, commit)` 消费会话，提交或回滚后无法复用。会话被丢弃时必须释放连接并放弃尚未提交的事务，驱动内部禁止自动重连后继续同一笔写入。

[事务注册表](../src/transactions.rs) 使用 UUID 标识事务并绑定登录会话和连接名。每个会话只允许一个工作线程操作。运行查询时不持有全局目录锁，忙碌中的会话不参与空闲淘汰。当前上限为 16 个会话，空闲超过 120 秒关闭。请求层另有 6 个并发工作槽。

## 新增数据库

1. 在 `src/drivers/` 新建模块，实现 `DatabaseDriver`。协议兼容的数据库可以复用已有驱动，涉及独有鉴权、目录或 SQL 语法时要单独验证。
2. 在 `Engine` 增加类型，在 `PROFILES` 注册唯一名称、方言、默认端口、默认库、事务与编辑能力以及连接说明。补充 `Remote::open` 的工厂分支。必要时调整用户、模式名等字段校验。避免在错误中返回完整连接串或密码。
3. 关系型驱动可借用 `metadata::objects` 聚合系统表。按顺序返回对象类型、对象名、列名、类型、主键标记、可空标记、所属对象。两个标记均用整数 0 或 1。只提供列摘要时应明确标注。
4. 保留超出 JavaScript 安全整数范围的精确值，按字符串返回。限制读取大小，可用 `QueryResult::push` 和 `RESULT_BUDGET`。达到上限要标记截断。写入遇到未知结果时不要自动重试。
5. 浏览器从 `GET /api/drivers` 读取能力，已有方言可复用连接选择器及事务按钮。新增方言时检查 `web/dialects.js` 中的标识符引用、预览和格式化，`web/editor.js` 中的语言配置，以及 `src/transactions.rs` 中的语句解析。特有表单项在 `web/navigator.js` 处理。
6. 补充驱动测试、`tests/api.rs` 中的注册和权限测试以及 `web/tests/` 中的方言测试。用可丢弃的实例测试真实登录、对象加载、读写、截断、事务隔离和编辑冲突，更新 README 的验证范围。

## 本机 HTTP 接口

请求需带 `X-FerrumDB: 1`，Host 使用本机服务地址，浏览器 Origin 必须同源。除导入文件外，POST 使用 `application/json`。除会话状态、首次设置和登录外，接口还需 `Authorization: Bearer <token>`。未登录或令牌失效返回 401，权限不足返回 403。服务器按当前账号和分组授权过滤连接清单，并在元数据、执行、事务和单元格编辑接口重新检查权限。连接清单只返回连接名和数据库类型。

| 方法及路径 | 请求或用途 |
| --- | --- |
| `GET /api/session` | 返回 `setup` 和 `user`，未登录时 `user` 为 null |
| `POST /api/setup` | 首次设置 `admin` 密码，传 `password`。成功返回 `token` 与 `user`，仅可设置一次 |
| `POST /api/login` | 传 `username`、`password`，成功返回 `token` 与 `user` |
| `POST /api/logout` | 注销当前令牌，释放所属事务 |
| `POST /api/password` | 传 `current` 和新密码 `password`，成功后需重新登录 |
| `GET /api/admin` | 管理员读取账号、分组与连接，账号的 `connections` 为直接授权，`effective` 为最终权限 |
| `POST /api/admin` | 管理员按 `action` 编辑账号和分组，成功后返回最新管理数据 |
| `GET /api/drivers` | 驱动清单、方言和功能标记 |
| `GET /api/connections` | 当前账号可用的远程连接和本地 SQLite 文件 |
| `POST /api/connect` | `name`、`driver`，远程另传 `host`、`port`、`database`、`user`、`password`、`tls`，MongoDB 可传 `auth_source` |
| `POST /api/import?name=shop.db` | 请求体为 SQLite 文件字节，最大 32 MiB |
| `POST /api/schema` | `{"name":"store_demo.db"}` |
| `POST /api/query` | `name`、`sql`、`limit`，手动事务必须附带 `transaction`。原生命令也通过字符串 `sql` 传递 |
| `POST /api/transaction` | `action` 可取 `begin`、`commit`、`rollback`，均传 `name`，结束时另传 `id` |
| `POST /api/cell` | `name` 与 `edit`，限自动提交模式 |
| `POST /api/disconnect` | 传 `name`，有未结束事务时拒绝断开 |

只有管理员可调用 `connect`、`import` 和 `disconnect`。账号管理的请求体示例如下，`groups` 使用分组 ID，`connections` 使用连接名称。更新时需提交完整的选择列表，传入空数组将清空对应授权。更新账号时省略 `password` 以保留原密码。

```json
{"action":"create_group","name":"运营组","connections":["store_demo.db"]}
```

```json
{"action":"update_user","id":3,"groups":[2],"connections":[]}
```

其他操作有 `create_user`（账号 `username`、初始密码 `password`，可选 `groups`、`connections`）、`update_group`（`id`、`name`、`connections`）、`delete_user` 和 `delete_group`（均需要 `id`）。

下面的 Python 示例使用已有账号登录，在事务中查询示例库订单，最后回滚并退出。运行 `make run`，在浏览器中完成管理员初始化后，另开终端运行示例。

```python
import json
from getpass import getpass
from urllib.request import Request, urlopen

headers = {"X-FerrumDB": "1", "Content-Type": "application/json"}

def post(route, **data):
    request = Request(
        "http://127.0.0.1:8978/api/" + route,
        data=json.dumps(data).encode(),
        headers=headers,
    )
    with urlopen(request, timeout=30) as reply:
        return json.load(reply)

login = post("login", username="admin", password=getpass("管理员密码 "))
headers["Authorization"] = "Bearer " + login["token"]
name = "store_demo.db"
try:
    handle = post("transaction", name=name, action="begin")["id"]
    print(post("query", name=name, transaction=handle, sql="SELECT count(*) FROM orders", limit=1))
    post("transaction", name=name, action="rollback", id=handle)
finally:
    post("logout")
```

事务编号必须作为字符串传递。省略 `transaction` 表示自动提交，拼错字段或传入 `null` 会被拒绝。已失效的事务返回 HTTP 409 并设置 `transaction_closed`。执行异常后可能已回滚，提交请求中断时结果可能未知，应先检查实际数据。连接名不匹配或会话忙时保留原事务。

单元格编辑请求示例中，`key` 必须包含完整主键，`original` 使用查询返回的原值。`value` 用字符串传递新值，允许空值时可传 `null`。以下为请求格式示例，提交会修改数据。

```json
{
  "name": "shop",
  "edit": {
    "table": "products",
    "column": "name",
    "key": {"id": 7},
    "original": "旧名称",
    "value": "新名称"
  }
}
```

## 可选集成测试

`make check` 默认不连接外部数据库。以下测试会写入数据，只能指向可丢弃且有相应权限的独立测试库。先执行 `make build` 生成前端资源和调试二进制。

| 测试 | 准备条件 |
| --- | --- |
| `cargo test --locked pg::tests -- --ignored` | `TEST_POSTGRES_URL` 指向可建表和视图的 PostgreSQL 测试库 |
| `cargo test --locked mongo_roundtrip -- --ignored` | `TEST_MONGO_PORT` 指向隔离的本机免认证 MongoDB 实例 |
| `cargo test --locked mssql_roundtrip -- --ignored` | 设置 `TEST_MSSQL_HOST`、`TEST_MSSQL_USER`、`TEST_MSSQL_PASSWORD`、`TEST_MSSQL_DATABASE`，可选 `TEST_MSSQL_PORT` 和 `TEST_MSSQL_TLS` |

`tests/live.py` 通过标准输入接收 JSON 数组，每项为省略 `name` 的连接请求。它会启动临时 FerrumDB 服务，由管理员建立连接并授权，再由普通账号验证元数据和读写权限。每次重建同名连接时，脚本会检查旧授权是否失效，并按驱动能力检查手动事务、自动提交隔离、旧值冲突和结果截断。测试结束后清理创建的表、集合或键。以下命令假设本机有专用 Redis 测试实例。

```sh
printf '%s\n' '[{"driver":"Redis","host":"127.0.0.1","port":6379,"database":"0","tls":false}]' | python3 tests/live.py
```

该脚本已用于 PostgreSQL、MySQL、MariaDB、TiDB、Redis、MongoDB 和 ClickHouse。请通过标准输入传递临时凭据，避免将密码写入命令历史或提交到仓库。
