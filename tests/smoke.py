"""Optional browser smoke test. Run from the repository root after cargo build."""
import csv
import os
import secrets
import shutil
import sqlite3
import subprocess
import tempfile
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


def query(page, sql, expected):
    page.locator(".cm-content").click()
    page.keyboard.press("Control+a")
    page.keyboard.insert_text(sql)
    page.keyboard.press("Control+Enter")
    expect(page.locator("#grid")).to_contain_text(expected)


def check_last_tab(page):
    tabs = page.locator("#tabs .tab")
    close = tabs.locator("[data-close]")
    close.click()
    expect(tabs).to_have_count(0)
    expect(page.locator("#toolbar")).to_be_hidden()
    expect(page.locator("#panes")).to_be_hidden()
    expect(page.locator("#empty-workspace")).to_be_visible()
    expect(page.locator("#grid")).to_be_empty()
    page.click("#refresh")
    expect(page.locator("#toast")).to_contain_text("已刷新")
    expect(tabs).to_have_count(0)

    page.click("#add")
    expect(tabs).to_have_count(1)
    expect(page.locator("#empty-workspace")).to_be_hidden()
    expect(page.locator(".cm-placeholder")).to_be_visible()
    page.click("#tx-begin")
    expect(page.locator("#tx-status")).to_have_text("事务中")
    close.click()
    expect(page.locator("#toast")).to_contain_text("请先提交或回滚")
    expect(tabs).to_have_count(1)
    page.click("#tx-rollback")
    expect(page.locator("#tx-begin")).to_be_enabled()

    query(page, "SELECT 1 AS unsaved", "unsaved")
    close.click()
    page.get_by_role("button", name="取消").click()
    expect(page.locator(".cm-content")).to_contain_text("unsaved")
    close.click()
    page.click('#modal [type="submit"]')
    expect(tabs).to_have_count(0)
    page.click("#empty-new")
    expect(page.locator(".cm-placeholder")).to_be_visible()
    close.click()
    expect(tabs).to_have_count(0)


def check_member_access(page):
    page.set_viewport_size({"width": 1280, "height": 800})
    page.click("#admin")
    page.click("#admin-groups")
    page.click("#admin-create")
    page.fill("#admin-form [name=name]", "分析组")
    page.check('#admin-form [name=connections][value="sample.db"]')
    page.click('#admin-form [type="submit"]')
    expect(page.locator(".admin-row")).to_contain_text("分析组")

    password = secrets.token_urlsafe(20)
    page.click("#admin-users")
    page.click("#admin-create")
    page.fill("#admin-form [name=username]", "alice")
    page.fill("#admin-form [name=password]", password)
    page.check("#admin-form [name=groups]")
    page.click('#admin-form [type="submit"]')
    member = page.locator(".admin-row").filter(has_text="alice")
    expect(member).to_contain_text("sample.db")
    page.click("#modal [data-dismiss]")
    page.click("#logout")

    page.fill("#auth-form [name=username]", "alice")
    page.fill("#auth-form [name=password]", password)
    page.click('#auth-form [type="submit"]')
    expect(page.locator("#db")).to_have_value("sample.db")
    expect(page.locator("#db option")).to_have_count(1)
    expect(page.locator("#tree .db-name")).to_have_count(1)
    expect(page.locator("#tree")).not_to_contain_text("store_demo.db")
    expect(page.locator("#admin")).not_to_be_visible()
    expect(page.locator("#connect")).not_to_be_visible()
    expect(page.locator("#saved-list")).not_to_contain_text("我的收藏")
    page.click('#tree [title="test"]')
    expect(page.locator("#grid")).to_contain_text("saved")


def check(page, folder, url):
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto(url)
    password = secrets.token_urlsafe(20)
    page.fill("#auth-form [name=password]", password)
    page.fill("#auth-form [name=confirm]", password)
    page.click('#auth-form [type="submit"]')
    expect(page.locator("#pager")).to_contain_text("86 行")
    page.click('[title="下一页"]')
    expect(page.locator("#pager")).to_contain_text("2 / 5")
    page.fill("#filter", "上海")
    expect(page.locator("#grid tbody tr").first).to_contain_text("上海")
    page.click('[data-col="0"]')
    page.click("#export")
    with page.expect_download() as download:
        page.get_by_text("导出 CSV", exact=True).click()
    with download.value.path().open(encoding="utf-8-sig") as file:
        rows = list(csv.DictReader(file))
    assert rows and all(row["city"] == "上海" for row in rows)
    ids = [int(row["order_id"]) for row in rows]
    assert ids == sorted(ids)

    page.click('#tree [title="orders"]')
    expect(page.locator("#grid")).to_contain_text("customer_id")
    page.click('#tree [aria-label="展开或折叠 orders"]')
    expect(page.locator("#tree")).to_contain_text("created_at")
    page.click('#tree [title="products"]')
    expect(page.locator("#grid")).to_contain_text("无线机械键盘")
    page.locator("#grid tbody tr").first.locator('[data-index="2"]').dblclick()
    page.fill("#modal textarea", "新键盘")
    page.click('#modal [type="submit"]')
    expect(page.locator("#grid")).to_contain_text("新键盘")
    with sqlite3.connect(folder / "store_demo.db") as conn:
        assert conn.execute("SELECT name FROM products WHERE id=1").fetchone() == ("新键盘",)

    page.click("#connect")
    expect(page.locator("#engine option")).to_have_count(14)
    page.select_option("#engine", "MongoDB")
    expect(page.locator("#auth-source")).to_be_visible()
    expect(page.locator("[name=port]")).to_have_value("27017")
    page.fill("#modal [name=password]", "form-reset-check")
    page.select_option("#engine", "Oracle")
    expect(page.locator("#modal [name=password]")).to_have_value("")
    expect(page.locator("#auth-source")).not_to_be_visible()
    expect(page.locator("#db-label")).to_have_text("服务名")
    expect(page.locator("#driver-note")).to_contain_text("Instant Client")
    page.select_option("#engine", "Dameng")
    expect(page.locator("#db-label")).to_have_text("模式名")
    page.select_option("#engine", "Redis")
    expect(page.locator("[name=database]")).to_have_value("0")
    expect(page.locator("#driver-note")).not_to_contain_text("支持手动事务")
    page.select_option("#engine", "SQLite")
    expect(page.locator("#remote-options")).not_to_be_visible()
    page.fill("#db-name", "sample")
    page.click('#modal [type="submit"]')
    expect(page.locator("#db")).to_have_value("sample.db")
    query(page, "CREATE TABLE test (id INTEGER PRIMARY KEY, txt TEXT)", "执行成功")
    expect(page.locator('#tree [title="test"]')).to_have_count(1)
    query(page, "INSERT INTO test VALUES (1, '<b>原文</b>')", "影响 1 行")
    query(page, "SELECT * FROM test", "<b>原文</b>")
    assert not page.locator("#grid td b").count()
    query(page, "SELECT * FROM missing", "执行失败")
    query(page, "select 7 as lucky", "lucky")
    page.click("#tx-begin")
    expect(page.locator("#tx-status")).to_have_text("事务中")
    query(page, "UPDATE test SET txt='pending' WHERE id=1", "影响 1 行")
    query(page, "SELECT txt FROM test", "pending")
    with sqlite3.connect(folder / "sample.db") as conn:
        assert conn.execute("SELECT txt FROM test").fetchone() == ("<b>原文</b>",)
    page.click("#tx-rollback")
    expect(page.locator("#tx-begin")).to_be_enabled()
    query(page, "SELECT txt FROM test", "<b>原文</b>")
    page.click("#tx-begin")
    expect(page.locator("#tx-status")).to_have_text("事务中")
    query(page, "UPDATE test SET txt='saved' WHERE id=1", "影响 1 行")
    page.click("#tx-commit")
    expect(page.locator("#tx-begin")).to_be_enabled()
    with sqlite3.connect(folder / "sample.db") as conn:
        assert conn.execute("SELECT txt FROM test").fetchone() == ("saved",)
    page.click("#tx-begin")
    expect(page.locator("#tx-status")).to_have_text("事务中")
    query(page, "INSERT INTO test VALUES (1,'duplicate')", "事务已回滚")
    expect(page.locator("#run")).to_be_disabled()
    page.click("#tx-auto")
    query(page, "select 7 as lucky", "lucky")
    page.click("#format")
    expect(page.locator(".cm-content")).to_contain_text("SELECT")
    page.click("#save")
    page.fill('input[name="title"]', "我的收藏")
    page.click('#modal [type="submit"]')
    page.click("#history")
    expect(page.locator("#modal")).to_contain_text("missing")
    page.keyboard.press("Escape")
    page.click("#theme")
    expect(page.locator("html")).to_have_class("dark")
    page.reload()
    expect(page.locator("#pager")).to_contain_text("86 行")
    check_last_tab(page)
    page.get_by_text("我的收藏", exact=True).click()
    expect(page.locator("#tabs .tab")).to_have_count(1)
    expect(page.locator("#db")).to_have_value("sample.db")
    page.click("#run")
    expect(page.locator("#grid")).to_contain_text("lucky")
    page.click("#tabs [data-close]")
    page.click("#new")
    expect(page.locator("#db")).to_have_value("sample.db")
    expect(page.locator(".cm-placeholder")).to_be_visible()
    page.set_viewport_size({"width": 390, "height": 844})
    page.click("#tabs [data-close]")
    expect(page.locator("#tabs .tab")).to_have_count(0)
    page.click("#show-nav")
    page.click('#tree [title="customers"]')
    expect(page.locator("#grid")).to_contain_text("陈思远")
    expect(page.locator("aside")).not_to_be_visible()
    check_member_access(page)
    assert not errors, errors


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder, sync_playwright() as p:
        env = {**os.environ, "FERRUMDB_DATA_DIR": folder, "FERRUMDB_PORT": "0"}
        env.pop("FERRUMDB_ADMIN_PASSWORD", None)
        server = subprocess.Popen(
            ["target/debug/ferrumdb"],
            env=env,
            stdout=subprocess.PIPE,
            text=True,
        )
        try:
            url = server.stdout.readline().strip().split()[-1]
            browser = p.chromium.launch(executable_path=shutil.which("chromium"))
            page = browser.new_page()
            page.set_default_timeout(7500)
            check(page, Path(folder), url)
            browser.close()
            print("FerrumDB browser smoke test passed")
        finally:
            server.terminate()
            server.wait(timeout=5)
