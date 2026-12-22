-- 演示商城。金额单位为人民币元，时间为北京时间。
CREATE TABLE customers (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    city TEXT NOT NULL,
    email TEXT UNIQUE NOT NULL
);

CREATE TABLE categories (
    id INTEGER PRIMARY KEY,
    name TEXT UNIQUE NOT NULL
);

CREATE TABLE products (
    id INTEGER PRIMARY KEY,
    category_id INTEGER NOT NULL REFERENCES categories(id),
    name TEXT NOT NULL,
    price NUMERIC NOT NULL CHECK (price >= 0),
    stock INTEGER NOT NULL CHECK (stock >= 0)
);

CREATE TABLE orders (
    id INTEGER PRIMARY KEY,
    customer_id INTEGER NOT NULL REFERENCES customers(id),
    status TEXT NOT NULL DEFAULT '处理中'
        CHECK (status IN ('已完成', '处理中', '已发货', '已取消')),
    total_amount NUMERIC NOT NULL DEFAULT 0 CHECK (total_amount >= 0),
    created_at TEXT NOT NULL DEFAULT (datetime('now', '+8 hours'))
);

CREATE TABLE order_items (
    order_id INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    product_id INTEGER NOT NULL REFERENCES products(id),
    quantity INTEGER NOT NULL CHECK (quantity > 0),
    unit_price NUMERIC NOT NULL CHECK (unit_price >= 0),
    PRIMARY KEY (order_id, product_id)
);

CREATE TABLE payments (
    id INTEGER PRIMARY KEY,
    order_id INTEGER UNIQUE NOT NULL REFERENCES orders(id),
    method TEXT NOT NULL,
    amount NUMERIC NOT NULL CHECK (amount >= 0),
    paid_at TEXT NOT NULL
);

CREATE TABLE shipments (
    id INTEGER PRIMARY KEY,
    order_id INTEGER UNIQUE NOT NULL REFERENCES orders(id),
    carrier TEXT NOT NULL,
    tracking_no TEXT UNIQUE NOT NULL,
    shipped_at TEXT NOT NULL
);

CREATE INDEX idx_orders_customer ON orders(customer_id);
CREATE INDEX idx_orders_created ON orders(created_at);
CREATE INDEX idx_products_category ON products(category_id);

CREATE TRIGGER mark_shipped AFTER INSERT ON shipments
BEGIN
    UPDATE orders SET status = '已发货' WHERE id = NEW.order_id AND status = '处理中';
END;

CREATE VIEW customer_summary AS
SELECT c.id, c.name, c.city, count(o.id) AS completed_orders,
       round(coalesce(sum(o.total_amount), 0), 2) AS total_spent
FROM customers c LEFT JOIN orders o ON c.id = o.customer_id AND o.status = '已完成'
GROUP BY c.id;

CREATE VIEW daily_sales AS
SELECT date(paid_at) AS day, count(*) AS paid_orders, round(sum(amount), 2) AS revenue
FROM payments GROUP BY date(paid_at);

INSERT INTO categories VALUES (1,'电脑外设'), (2,'办公用品'), (3,'数码配件'), (4,'生活家居');
INSERT INTO products VALUES
    (1,1,'无线机械键盘',599,52), (2,1,'静音鼠标',129.90,145),
    (3,1,'显示器支架',269,63), (4,1,'降噪耳机',899,32),
    (5,2,'网格笔记本',29.80,214), (6,2,'金属签字笔',48,166),
    (7,2,'文件收纳盒',39.90,92), (8,2,'桌面日历',25.50,74),
    (9,3,'移动硬盘 1TB',649,41), (10,3,'双口充电器',169,95),
    (11,3,'编织数据线',35.90,172), (12,3,'多功能扩展坞',319,50),
    (13,4,'阅读台灯',239,42), (14,4,'真空保温杯',119.90,73),
    (15,4,'亚麻靠垫',79.80,88), (16,4,'木质置物架',189,23);

WITH people(id, name, city) AS (VALUES
    (1,'陈思远','上海'), (2,'林雨桐','杭州'), (3,'王浩然','北京'), (4,'张悦','深圳'),
    (5,'李明轩','广州'), (6,'周宁','成都'), (7,'刘嘉琪','南京'), (8,'吴昊','武汉'),
    (9,'苏晓彤','苏州'), (10,'孙一鸣','天津'), (11,'许清','重庆'), (12,'朱文博','宁波'),
    (13,'赵欣妍','西安'), (14,'郑宇航','厦门'), (15,'高磊','青岛'), (16,'胡静','长沙'),
    (17,'宋佳','合肥'), (18,'何俊杰','大连'), (19,'黄子涵','福州'), (20,'杨洋','无锡'),
    (21,'蒋楠','昆明'), (22,'杜雪','泉州'), (23,'徐晨','济南'), (24,'唐婧','南昌')
)
INSERT INTO customers SELECT id, name, city, 'customer' || id || '@example.com' FROM people;

-- 固定序列让示例查询在每次初始化时得到相同的结果。
WITH RECURSIVE offsets(n) AS (VALUES (0) UNION ALL SELECT n + 1 FROM offsets WHERE n < 85)
INSERT INTO orders (id, customer_id, status, created_at)
SELECT 10482 - n, 1 + (n * 7 + n / 24) % 24,
       CASE WHEN n IN (0, 1, 4, 6) THEN '处理中'
            WHEN n % 11 = 3 THEN '已取消' ELSE '已完成' END,
       datetime('2026-05-18 14:32:06', printf('-%d seconds', n * 64800 + n * 18477 % 42000))
FROM offsets;

WITH lines AS (
    SELECT id, 1 + id * 3 % 16 AS sku, 1 + id % 3 AS qty FROM orders
    UNION ALL
    SELECT id, 1 + (id * 3 + 7) % 16, 1 FROM orders WHERE id % 5 IN (0, 2, 3)
)
INSERT INTO order_items
SELECT l.id, l.sku, l.qty, p.price FROM lines l JOIN products p ON p.id = l.sku;
UPDATE orders SET total_amount = (
    SELECT round(sum(quantity * unit_price), 2) FROM order_items WHERE order_id = orders.id
);

INSERT INTO payments (order_id, method, amount, paid_at)
SELECT id, CASE id % 3 WHEN 0 THEN '微信支付' WHEN 1 THEN '支付宝' ELSE '银联' END,
       total_amount, datetime(created_at, '+2 minutes')
FROM orders WHERE status <> '已取消';

INSERT INTO shipments (order_id, carrier, tracking_no, shipped_at)
SELECT id, CASE id % 2 WHEN 0 THEN '顺丰速运' ELSE '京东物流' END,
       'DEMO' || id, datetime(created_at, '+6 hours')
FROM orders WHERE status = '已完成' OR id IN (10481, 10478);
