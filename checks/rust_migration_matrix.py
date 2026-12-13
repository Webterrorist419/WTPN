"""Upgrade isolated databases built by the old migrations, with no external API calls."""
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from rust_compare import connection, migrations, config


def initialize(version, temp):
    (temp / "data").mkdir()
    connection.DB_PATH = temp / "data/vpn_bot.db"
    migrations.LATEST_VERSION = version
    migrations.run_migrations()
    with connection.get_db() as db:
        assert db.execute("SELECT version FROM schema_version").fetchone()[0] == version
        uid = db.execute("INSERT INTO users(telegram_id,referral_code,personal_balance) "
                         "VALUES(9929381,'legacyQa',25000)").lastrowid
        tid = db.execute("INSERT INTO tariffs(name,duration_days,group_id,price_minor,max_ips) "
                         "VALUES('QA',30,1,100,2)").lastrowid
        sid = db.execute("INSERT INTO servers(name,host,port,web_base_path,login,password,protocol) "
                         "VALUES('QA','127.0.0.1',19245,'qa','notreal','placeholder','http')").lastrowid
        db.execute("INSERT INTO vpn_keys(user_id,tariff_id,custom_name,expires_at,sub_id,server_id,panel_email) "
                   "VALUES(?,?,'Existing',datetime('now','+30 days'),'QA-existing-sub',?,'user_qa')", (uid, tid, sid))
        db.execute("UPDATE pages SET text_custom='Existing layout' WHERE page_key='main'")
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('qa-private','keep-this-value')")
    (temp / "rust-config.json").write_text(json.dumps({
        "bot_token": config.BOT_TOKEN, "admin_ids": [1], "language": "ru", "database": "data/vpn_bot.db",
        "telegram_api": ["http://127.0.0.1:19283"], "telegram_oauth": ["https://oauth.telegram.org"],
    }))


def check(binary, version, temp):
    initialize(version, temp)
    for _ in range(2):
        process = subprocess.run([binary, "--check"], cwd=temp, capture_output=True, timeout=10)
        assert process.returncode == 0, (version, process.stderr[-270:])
    with sqlite3.connect(connection.DB_PATH) as c:
        assert c.execute("SELECT version FROM schema_version").fetchone() == (141,)
        assert c.execute("SELECT u.personal_balance,k.sub_id,k.custom_name FROM users u "
                         "JOIN vpn_keys k ON k.user_id=u.id WHERE u.telegram_id=9929381").fetchone() == (
                             25000, "QA-existing-sub", "Existing")
        assert c.execute("SELECT text_custom FROM pages WHERE page_key='main'").fetchone() == ("Existing layout",)
        assert c.execute("SELECT value FROM settings WHERE key='qa-private'").fetchone() == ("keep-this-value",)
        assert not c.execute("PRAGMA foreign_key_check").fetchall()
        assert c.execute("PRAGMA quick_check").fetchone() == ("ok",)
    backups = list((temp / "data").glob("*.bak"))
    assert len(backups) == int(version < 141)
    for backup in backups:
        with sqlite3.connect(backup) as c:
            assert c.execute("SELECT version FROM schema_version").fetchone() == (version,)
            assert c.execute("SELECT sub_id FROM vpn_keys").fetchone() == ("QA-existing-sub",)
    print(version, "=> 141 twice, original subscription, balance, settings, layout, backup OK")


def reject_unknown(binary, temp):
    initialize(141, temp)
    with sqlite3.connect(connection.DB_PATH) as db:
        db.execute("UPDATE schema_version SET version=142")
    process = subprocess.run([binary, "--check"], cwd=temp, capture_output=True, timeout=10)
    assert process.returncode != 0
    with sqlite3.connect(connection.DB_PATH) as db:
        assert db.execute("SELECT version FROM schema_version").fetchone() == (142,)
        assert db.execute("SELECT sub_id FROM vpn_keys").fetchone() == ("QA-existing-sub",)
    print("Newer schema rejected, original data retained")


if __name__ == "__main__":
    executable = str(Path(sys.argv[1]).resolve())
    for schema in range(134, 142):
        with tempfile.TemporaryDirectory() as work:
            check(executable, schema, Path(work))
    with tempfile.TemporaryDirectory() as work:
        reject_unknown(executable, Path(work))
