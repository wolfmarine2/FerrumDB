# FerrumDB

FerrumDB 是用 Rust 编写的本地数据库管理工作台。交互布局参考 [CloudBeaver](https://github.com/dbeaver/cloudbeaver)。浏览器中可以同时管理多种连接、浏览数据库对象、运行查询和编辑数据。后端使用 Axum 和统一的 [DatabaseDriver 接口](docs/drivers.md)，前端使用 JavaScript 和 CodeMirror 6，构建后嵌入 Rust 可执行文件。

![FerrumDB 中文工作台，左侧为多个数据库连接，右侧为事务中的订单查询](docs/workbench.png)

## 快速开始

需要 Rust 1.90 或更高版本、Node.js 22 或 24、npm、Make 和 C 编译器。Linux 还需 OpenSSL 开发包和 pkg-config。SQLite 随程序编译。Oracle 单独需要客户端库。

```sh
make run
```

在服务所在机器上，用浏览器打开终端输出的地址。默认监听 `127.0.0.1:8978`。首次运行自动在 `data/` 创建 SQLite 示例库 `store_demo.db`，打开工作台会显示 86 笔订单。要试用手动事务，可新建查询，选择示例库，点击“开始事务”后逐条执行以下两句，再点“回滚”并重新查询。

```sql
UPDATE orders SET total_amount = total_amount + 1 WHERE id = 10482;
SELECT id, total_amount FROM orders WHERE id = 10482;
```

不用 Make 时，在项目根目录依次运行以下命令。

```sh
npm --prefix web ci --ignore-scripts
npm --prefix web run build
cargo run --locked
```

前端变更后需重建资源并重启服务。发行构建运行 `make web` 和 `cargo build --release --locked`，产物为 `target/release/ferrumdb`。运行时无需 Node.js。

| 环境变量 | 默认值 | 用途 |
| --- | --- | --- |
| `FERRUMDB_PORT` | `8978` | 本机监听端口，设为 0 时由系统分配 |
| `FERRUMDB_DATA_DIR` | `./data` | SQLite 文件目录，相对服务启动时的工作目录 |

## 数据库支持

“手动事务”和“单元格编辑”指工作台工具栏和结果表格提供的功能。所有驱动都可通过查询编辑器执行受支持的读写操作，实际权限取决于数据库账号。实测范围限于表中本地实例，未覆盖所有版本、证书、鉴权和集群配置。

| 数据库 | 默认端口 | 手动事务 | 单元格编辑 | 连接说明与实测范围 |
| --- | ---: | :---: | :---: | --- |
| SQLite | 文件 | ✓ | ✓ | 内嵌引擎，已实测 |
| PostgreSQL | 5432 | ✓ | ✓ | 当前模式，已实测 17.6 |
| MySQL | 3306 | ✓ | ✓ | 已实测 8.4，建议使用 InnoDB |
| MariaDB | 3306 | ✓ | ✓ | 已实测 11.4，建议使用 InnoDB |
| SQL Server | 1433 | ✓ | — | SQL Server 身份验证、默认架构，待实测 |
| Oracle | 1521 | ✓ | — | 填服务名，远程使用 TCPS 监听端口，待实测 |
| Redis | 6379 | — | — | 数据库填序号，已实测 7 |
| MongoDB | 27017 | — | — | 单节点直连，认证库默认 admin，已实测 7 |
| ClickHouse | 8443 | — | — | HTTPS 接口，本机 HTTP 通常为 8123，已实测 24.8 |
| TiDB | 4000 | ✓ | — | MySQL 协议，已实测 8.5 |
| OceanBase | 2881 | ✓ | — | MySQL 模式租户，用户通常为 `用户名@租户名`，待实测 |
| openGauss | 5432 | ✓ | — | PostgreSQL 兼容模式，待实测 |
| KingbaseES | 54321 | ✓ | — | PostgreSQL 兼容模式，待实测 |
| 达梦 DM8 | 5236 | — | — | 实验性原生协议，数据库填模式名，待实测 |

- Oracle 需在运行 FerrumDB 的机器上安装 Oracle Instant Client 19 或更高版本，配置动态库搜索路径和 TCPS 信任链。SQL Server 通过 TDS 连接，目前限单条可解析的 T-SQL。
- openGauss 和 KingbaseES 需要兼容 PostgreSQL 的握手、鉴权、预备语句、超时设置及 `information_schema` 视图。厂商专用鉴权方式可能无法连接。达梦支持常规查询、增删改和基础 DDL，外部 LOB 需用 SQL 截取，特殊类型可先转为文本。
- MySQL 和 MariaDB 只能回滚事务表的写入。MyISAM 等非事务表上的写入会立即生效。ClickHouse 查询请省略 `FORMAT`，由驱动使用 `JSONCompact` 读取结果。

## 使用工作台

1. **新建连接**。选择数据库类型，填写主机、实际端口、数据库、用户和密码。SQLite 支持新建空库，或导入不超过 32 MiB 的文件副本。导入前先关闭原库并完成 WAL 检查点。可将已备份的 `.db`、`.sqlite`、`.sqlite3` 文件直接放进数据目录后刷新导航。
2. **浏览对象**。点击表或视图预览前 500 行。展开表查看字段，点击字段插入带方言引号的标识符。对象右侧的省略号可查看结构。部分数据库只返回列定义摘要，迁移前请使用对应数据库的导出工具。
3. **执行查询**。用 Ctrl 或 ⌘ + Enter 运行选中内容或全文，每次执行一条语句或命令。Alt + Shift + F 格式化，Ctrl + Space 触发补全。自动提交模式下每次请求独立连接，临时表和会话设置不会跨请求保留。
4. **控制事务**。点击工具栏的事务按钮，当前标签页将独占一个连接，其他标签页继续独立执行。手动事务限单条 `SELECT`、`INSERT`、`UPDATE`、`DELETE`，请使用按钮提交或回滚。执行失败时服务会尝试回滚并关闭事务。空闲 120 秒后会释放连接，丢弃未提交的事务变更。遇到网络错误请先核实实际结果，切勿直接重复写入。
5. **编辑数据**。在自动提交模式的普通表预览中双击非主键单元格。保存时校验完整主键和原值，冲突时取消写入。MySQL 和 MariaDB 只允许编辑 InnoDB 表。视图、联表、缺少主键、二进制及不支持的类型请用 SQL 修改。
6. **处理结果**。按列排序、筛选、复制，或导出已加载的筛选结果为 CSV 或 JSON。默认最多显示 500 行，可设为 5000 行。达到行数或大小限制时结果会截断。行数上限不会限制写入影响范围，批量读取应使用稳定的排序和分页条件。
7. **收藏与历史**。Ctrl 或 ⌘ + S 将查询收藏到当前浏览器。历史仅保存在页面内存中，最多 100 条，可在设置中关闭。

### Redis 和 MongoDB

Redis 导航使用 `SCAN`，最多展示 500 个可解码为 UTF-8 的键，按键类型生成预览命令。使用字符串数组可保留空格和空参数。以下每行是一次独立请求。

```json
["SET", "example:greeting", "hello world", "EX", "60"]
```

```json
["GET", "example:greeting"]
```

MongoDB 导航最多展示 500 个集合。编辑器接受以命令名为首个字段的 JSON 文档，支持常用读写命令和扩展 JSON。示例查询会读取 customers 集合中的前 20 个匹配文档。

```json
{"find":"customers","filter":{"city":"杭州"},"limit":20}
```

## 安全和使用范围

适用于可信的单用户开发机器。服务仅监听 IPv4 回环地址，没有登录、账号隔离或权限分配。本机可访问该端口的进程也能操作已连接的数据库。不要将端口公开或转发到共享网络。请使用最小权限账号，修改重要数据前先备份。

远程连接配置只保存在服务进程内存中，断开或重启后需重新填写。默认开启 TLS，仅 `localhost`、`127.0.0.1` 和 `::1` 允许关闭。不要在收藏、脚本或仓库中保存凭据。SQLite 限制 ATTACH、加载扩展、手工事务控制和危险 PRAGMA 操作。

## 开发与测试

| 路径 | 内容 |
| --- | --- |
| `src/main.rs` | 本机监听器、内嵌资源 |
| `src/lib.rs`、`src/api.rs` | 数据模型、HTTP 接口、来源检查和并发限制 |
| `src/catalog.rs`、`src/transactions.rs` | 连接目录、事务与超时管理 |
| `src/drivers/` | 驱动接口、注册表、具体实现与驱动单元测试 |
| `web/` | 中文界面、编辑器、方言、导航、结果表格和 Node 测试 |
| `examples/store.sql` | 示例结构和数据 |
| `tests/` | HTTP、浏览器及真实数据库集成测试 |
| `.github/workflows/ci.yml` | 持续集成配置 |

```sh
make check
make smoke
```

`make check` 运行 Node 和 Rust 测试、rustfmt、Clippy。`make smoke` 另需 Python 3、Playwright Python 和 Chromium。测试使用独立服务和临时数据目录。如何接入新驱动、调用 API 和运行可选真库测试，见[驱动开发与验证](docs/drivers.md)。
