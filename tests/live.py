"""Optional loopback API checks. Supply disposable DB connection profiles on stdin."""
import json
import os
import secrets
from pathlib import Path
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
import uuid


class Failure(Exception):
    pass


def api(route, *, as_member=False, **data):
    token = member['token'] if as_member else admin_token
    headers = {"X-FerrumDB": "1", "Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(
        url + "/api/" + route,
        json.dumps(data).encode() if data else None,
        headers,
    )
    try:
        with urllib.request.urlopen(req, timeout=35) as reply:
            return json.load(reply)
    except urllib.error.HTTPError as error:
        raise Failure(json.load(error)["error"]) from None


def check(config, profile):
    def use(route, **data):
        return api(route, as_member=True, **data)

    name = "test_connection"
    table = "ferrum_" + uuid.uuid4().hex[:14]
    dialect = profile["dialect"]

    def query(sql, limit=10, **options):
        if not isinstance(sql, str):
            sql = json.dumps(sql)
        return use("query", name=name, sql=sql, limit=limit, **options)

    def metadata():
        objects = use("schema", name=name)
        return next(o for o in objects if o["name"] == table)

    api("connect", **dict(config, name=name))
    try:
        # Each profile reuses this alias. Previous grants must not follow it.
        assert use("connections") == []
        api("admin", action="update_user", id=member["user"]["id"], groups=[], connections=[name])
        assert use("connections") == [{"name": name, "driver": config["driver"]}]
        if dialect == "redis":
            assert query(["SET", table, "hello world", "EX", "60", "NX"])["rows"] == [["OK"]]
            try:
                assert query(metadata()["ddl"])["rows"] == [["hello world"]]
                assert query(["GET", table])["rows"] == [["hello world"]]
            finally:
                query(["DEL", table])
        elif dialect == "mongodb":
            query({"create": table})
            try:
                query({"insert": table, "documents": [{"name": "one"}, {"name": "two"}]})
                assert query(metadata()["ddl"], limit=1)["truncated"]
                assert query({"delete": table, "deletes": [{"q": {}, "limit": 0}]})["affected"] == 2
            finally:
                query({"drop": table})
        else:
            if dialect == "clickhouse":
                query(f"CREATE TABLE {table} (id Int32, label String) ENGINE=Memory")
            else:
                query(f"CREATE TABLE {table} (id INT PRIMARY KEY, label VARCHAR(30))")
            try:
                assert len(metadata()["columns"]) == 2
                query(f"INSERT INTO {table} VALUES (1, 'one'), (2, 'two')")
                select = f"SELECT label FROM {table} ORDER BY id"
                assert query(select, limit=1)["truncated"]
                assert query(select)["rows"] == [["one"], ["two"]]
                if profile["transactions"]:
                    for action, expected in [("rollback", "one"), ("commit", "next")]:
                        handle = use("transaction", name=name, action="begin")["id"]
                        query(f"UPDATE {table} SET label='next' WHERE id=1", transaction=handle)
                        assert query(select, transaction=handle)["rows"][0] == ["next"]
                        assert query(select)["rows"][0] == ["one"]
                        use("transaction", name=name, action=action, id=handle)
                        assert query(select)["rows"][0] == [expected]
                if profile["edit"]:
                    edit = dict(table=table, column="label", key={"id": 1}, original="next", value="edited")
                    use("cell", name=name, edit=edit)
                    assert query(select)["rows"][0] == ["edited"]
                    try:
                        use("cell", name=name, edit=dict(edit, value="stale"))
                    except Failure:
                        pass
                    else:
                        raise AssertionError("stale edit accepted")
            finally:
                query(f"DROP TABLE {table}")
    finally:
        api("disconnect", name=name)


if __name__ == "__main__":
    profiles = json.load(sys.stdin)
    assert profiles, "supply at least one disposable database"
    with tempfile.TemporaryDirectory() as folder:
        env = {**os.environ, "FERRUMDB_DATA_DIR": folder, "FERRUMDB_PORT": "0"}
        env.pop("FERRUMDB_ADMIN_PASSWORD", None)
        server = subprocess.Popen(
            [Path("target/debug/ferrumdb")],
            env=env,
            stdout=subprocess.PIPE,
            text=True,
        )
        try:
            url = server.stdout.readline().strip().split()[-1]
            admin_token = None
            admin_token = api("setup", password=secrets.token_urlsafe(20))["token"]
            credentials = dict(username="tester", password=secrets.token_urlsafe(20))
            api("admin", action="create_user", **credentials)
            member = api("login", **credentials)
            specs = {p["driver"]: p for p in api("drivers")}
            for config in profiles:
                print("Testing", config["driver"], flush=True)
                check(config, specs[config["driver"]])
                print("Passed", config["driver"], flush=True)
        finally:
            server.terminate()
            server.wait(timeout=5)
