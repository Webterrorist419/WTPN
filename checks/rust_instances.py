"""Exercise install.sh with a private filesystem tree and simulated system services."""
import hashlib
import json
import re
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path


def main(root):
    for directory in ("etc/systemd/system", "run/systemd/system", "opt", "etc/ssl/certs"):
        (root/directory).mkdir(parents=True)
    (root/"etc/ssl/certs/ca-certificates.crt").write_text("fixture")
    script = Path("install.sh").read_text().split("for _ in {1..60}; do")[0]
    assert script.rstrip().endswith('systemctl enable --now "$unit"')
    for prefix in ("/etc/", "/run/", "/opt/", "/var/www/"):
        script = script.replace(prefix, str(root)+prefix)
    script = script.replace("[[ $EUID -eq 0 ]]", "true")
    script = re.sub(r' -o (?:root|"\$account") -g "\$account"', "", script)
    stubs = r"""
systemctl(){ echo "$*" >>"$PWD_LOG"; }
runuser(){ shift 3; "$@"; }
id(){ return 1; }
getent(){ return 1; }
useradd(){ :; }
userdel(){ :; }
apt-get(){ return 1; }
curl(){ return 1; }
sleep(){ :; }
"""
    local = root/"test.sh"
    local.write_text(f'PWD_LOG="{root}/calls"\n'+stubs+script+"\ntrap - ERR\nexit 0\n")
    archive = root/"wtpn-x86_64-unknown-linux-musl.tar.gz"
    with tarfile.open(archive, "w:gz", compresslevel=1) as tar:
        tar.add(sys.argv[1], arcname="wtpn")
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    Path(str(archive)+".sha256").write_text(f"{digest}  {archive.name}\n")

    def run(*args, fail=False):
        result = subprocess.run(["bash", local, *args], cwd=root, capture_output=True, text=True)
        assert bool(result.returncode) == fail, (args, result.stderr, result.stdout)
        return result.stdout

    commercial, free = [root/"opt/wtpn"/name for name in ("prod", "free-prod")]
    for name, token in [("prod","123456:test"), ("free-prod","223456:test")]:
        cfg = json.loads(Path("rust-config.example.json").read_text())
        cfg.update(bot_token=token, admin_ids=[61], web_origin=f"https://{name}.example.org")
        if name == "prod":
            del cfg["edition"]
        else:
            cfg["edition"] = "free"
        conf = root/(name+".json")
        conf.write_text(json.dumps(cfg))
        run("install", name, root, conf)
        unit = (root/f"etc/systemd/system/wtpn-{name}.service").read_text()
        assert f"User=wtpn-{name}\n" in unit and f"WorkingDirectory={root}/opt/wtpn/{name}\n" in unit
    a, b = [json.loads((x/"rust-config.json").read_text()) for x in (commercial,free)]
    assert a["web_port"] != b["web_port"] and a["edition"]=="commercial" and b["edition"]=="free"
    run("install", "duplicate", root, root/"prod.json", fail=True)
    b["bot_token"]="323456:test"
    del b["web_port"]
    (root/"another.json").write_text(json.dumps(b))
    run("install", "another", root, root/"another.json", fail=True)
    db = commercial/"data/vpn_bot.db"
    other = free/"data/vpn_bot.db"
    # Build the actual pre-upgrade schema in this disposable installation.
    db.unlink()
    with sqlite3.connect(db) as c:
        for version in [134,135,136,137,139,140,141,142]:
            c.executescript((Path(__file__).resolve().parents[1]/f"src/sql/{version}.sql").read_text())
        c.execute("UPDATE schema_version SET version=142")
        c.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('installation_language','ru'),('mail_options','obsolete')")
        c.executemany("INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)", [
            ("cards_enabled","1"), ("cards_provider_token","ordinary-token"), ("cards_currency","RUB"),
            ("cards_yookassa_receipt","1"), ("yookassa_qr_enabled","1"),
            ("yookassa_shop_id","mock"), ("yookassa_secret_key","old-key"), ("platega_merchant_id","keep")])
        keep = {"id":"btn_intent_provider_platega","label":"custom","row":4,"is_hidden":False}
        old = {"id":"btn_intent_provider_yookassa_qr","label":"old"}
        c.execute("UPDATE pages SET buttons_default=?,buttons_custom=? WHERE page_key='payment_method_select'",
                  (json.dumps([old,keep]),json.dumps([keep,old])))
        uid=c.execute("INSERT INTO users(telegram_id,referral_code,personal_balance) VALUES(321,'abc',1234)").lastrowid
        c.execute("""INSERT INTO payments(user_id,order_id,payment_type,status,paid_at,purpose,description,charge_amount,charge_currency,nominal_amount_minor,payable_amount_minor)
                  VALUES(?,'legacy','yookassa_qr','paid',CURRENT_TIMESTAMP,'balance_topup','QA','12.50','RUB',1250,1250)""", (uid,))
        c.execute("""INSERT INTO payment_provider_orders(order_id,provider_id,payment_type,provider_payment_id,payment_url)
                  VALUES('legacy','yookassa_qr','yookassa_qr','historical','https://checkout.invalid')""")
        c.execute("INSERT INTO servers(name,host,port,web_base_path,login,password,protocol) VALUES('Local','127.0.0.1',8888,'/qa/','','','http')")
        c.execute("INSERT INTO vpn_keys(user_id,tariff_id,traffic_used,server_id,panel_email,sub_id) VALUES(?,1,123,1,'qa','preserve')",(uid,))
    c.close()
    free_before = other.read_bytes()
    run("upgrade","prod",root)
    assert free_before == other.read_bytes()
    backup, = db.parent.glob("vpn_bot.v142.*.bak")
    for path, version in [(db,144),(backup,142)]:
        with sqlite3.connect(path) as c:
            assert c.execute("PRAGMA integrity_check").fetchone()==("ok",)
            assert c.execute("SELECT version FROM schema_version").fetchone()==(version,)
            assert bool(c.execute("SELECT 1 FROM settings WHERE key='mail_options'").fetchone()) == (version==142)
            if version==144:
                settings = dict(c.execute("SELECT key,value FROM settings"))
                assert not any("yookassa" in key for key in settings)
                assert settings["cards_enabled"]=="0" and settings["platega_merchant_id"]=="keep"
                default,custom = c.execute("SELECT buttons_default,buttons_custom FROM pages WHERE page_key='payment_method_select'").fetchone()
                assert json.loads(default) == json.loads(custom) == [keep]
                assert c.execute("""SELECT status,charge_amount FROM payments WHERE order_id='legacy'""").fetchone() == ("paid","12.50")
                assert c.execute("""SELECT provider_payment_id,payment_url FROM payment_provider_orders WHERE order_id='legacy'""").fetchone() == ("historical",None)
                assert c.execute("SELECT last_subscription_at FROM users WHERE id=?", (uid,)).fetchone()[0] > 0
            assert c.execute("SELECT u.id,telegram_id,personal_balance,referral_code,traffic_used,sub_id FROM vpn_keys k JOIN users u ON u.id=k.user_id").fetchone()==(uid,321,1234,"abc",123,"preserve")
        c.close()
    before = db.read_bytes()
    run("upgrade","free-prod",root)
    run("backup","free-prod")
    run("remove","free-prod","free-prod")
    assert not free.exists() and before==db.read_bytes()
    assert "prod" in run("list")
    print("Both editions installed, v142 backup and data verified, isolated upgrade and removal OK")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        main(Path(folder))
