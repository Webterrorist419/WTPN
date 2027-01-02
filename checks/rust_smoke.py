"""Black-box compatibility checks against a disposable Linux process. Never uses production config."""
import concurrent.futures
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import Request, urlopen
from urllib.error import HTTPError

origin = "https://localhost"
bot = "123456:" + secrets.token_urlsafe(32)


class Browser:
    def __init__(self, base):
        self.base = base
        self.cookies = {}
        self.csrf = ""

    def call(self, path, body=None, expected=200, idem="", custom=None):
        headers = {"Content-Type": "application/json", "Origin": origin,
                   "Cookie": "; ".join(k + "=" + v for k, v in self.cookies.items()),
                   "X-CSRF-Token": self.csrf, "Idempotency-Key": idem, **(custom or {})}
        try:
            result = urlopen(Request(self.base + "/api/v1/" + path,
                                     json.dumps(body).encode() if body is not None else None, headers), timeout=30)
        except HTTPError as exc:
            result = exc
        with result:
            data = json.load(result)
            assert result.status == expected, (path, result.status, data.get("code"))
            for line in result.headers.get_all("Set-Cookie", []):
                key, value = line.split(";", 1)[0].split("=", 1)
                self.cookies[key] = value
            self.csrf = self.cookies.get("__Host-yadreno_csrf", "")
            return data


def subscription_formats(browser, database):
    options = {"subEnable": True, "subURI": "https://plain.example/sub/",
               "subJsonEnable": True, "subJsonURI": "https://json.example/custom/"}

    class Settings(BaseHTTPRequestHandler):
        def do_GET(self):
            assert self.path == "/qa/panel/api/clients/get/qa"
            self.send_response(200)
            self.end_headers()
            client = dict(email="qa", subId="abc123", enable=True, expiryTime=0, inboundIds=[1])
            self.wfile.write(json.dumps(dict(success=True, obj=client)).encode())

        def do_POST(self):
            assert self.path == "/qa/panel/api/setting/all"
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps({"success": True, "obj": options}).encode())

    with ThreadingHTTPServer(("127.0.0.1", 0), Settings) as panel:
        thread = threading.Thread(target=panel.serve_forever, daemon=True)
        thread.start()
        try:
            with sqlite3.connect(database) as db:
                db.execute("""INSERT INTO servers(id,name,host,port,web_base_path,login,password,protocol,api_token,panel_version)
                           VALUES(1,'QA','127.0.0.1',?,'/qa/','','','http','fixture','3.12.0')""", (panel.server_port,))
                db.execute("UPDATE vpn_keys SET server_id=1,panel_email='qa',sub_id='abc123' WHERE id=1")
                db.execute("UPDATE payments SET fulfillment_status='completed' WHERE vpn_key_id=1")
            path = "subscriptions/1/access"
            plain = browser.call(path)["url"]
            assert plain == "https://plain.example/sub/abc123"
            with sqlite3.connect(database) as db:
                db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('subscription_format','json')")
            access = browser.call(path)
            assert access["url"] == "https://json.example/custom/abc123"
            token = access["client_import_url"].split("token=")[1]
            assert browser.call("client-import/resolve", {"token": token, "client": "happ"})["url"] == access["url"]
            options["subJsonEnable"] = False
            assert browser.call(path, expected=503)["code"] == "panel_unavailable"
            with sqlite3.connect(database) as db:
                db.execute("UPDATE settings SET value='standard' WHERE key='subscription_format'")
            assert browser.call(path)["url"] == plain
            print("Ordinary and JSON delivery, signed import, disabled endpoint and switch back passed")
        finally:
            panel.shutdown()
            thread.join()


def exercise(base, database):
    a, b = Browser(base), Browser(base)
    assert a.call("bootstrap")["api_version"] == 1
    assert a.call("ui/settings")["language"] == "ru"
    assert a.call("me", expected=401)["code"] == "authentication_required"
    pw = secrets.token_urlsafe(24)
    credentials = {"login": "qa_user", "password": pw}
    a.call("auth/register", credentials, expected=403, custom={"Origin": "https://example.invalid"})
    new = a.call("auth/register", credentials)
    uid = new["account_id"]
    assert a.call("me")["account_id"] == uid
    for path in ["admin/ui/preview", "admin/ui/editor/state"]:
        assert a.call(path, expected=404)["code"] == "route_not_found"
    assert "/api/v1/admin/ui/preview" not in a.call("openapi.json")["paths"]
    a.call("auth/logout", {}, expected=403, custom={"X-CSRF-Token": "bad"})
    a.call("auth/logout", {})
    a.call("auth/login", {**credentials, "password": "no"}, expected=401)
    assert a.call("auth/login", credentials)["account_id"] == uid
    first = new["recovery_code"]
    assert len(first) == 43 and first.encode() not in database.read_bytes()
    def consume(session):
        try:
            return session.call("auth/recover", {"key": first})
        except AssertionError as e:
            assert e.args[0] == ("auth/recover", 401, "authentication_failed"), e
    pair = [Browser(base), Browser(base)]
    with concurrent.futures.ThreadPoolExecutor(2) as pool:
        results = list(pool.map(consume, pair))
    assert results.count(None) == 1
    b, restored = next((session, result) for session, result in zip(pair, results) if result)
    assert restored["account_id"] == uid and restored["recovery_code"] != first
    assert b.call("me")["credentials"]["recovered"]
    a.call("me", expected=401)
    Browser(base).call("auth/recover", {"key": first}, expected=401)
    changed = {**credentials, "password": secrets.token_urlsafe(24)}
    replacement = b.call("account/credentials", changed)["recovery_code"]
    b.call("auth/logout", {})
    Browser(base).call("auth/recover", {"key": restored["recovery_code"]}, expected=401)
    a.call("auth/login", credentials, expected=401)
    assert a.call("auth/login", changed)["account_id"] == uid
    assert not a.call("me")["credentials"]["recovered"]
    a.call("account/recovery/code", {"password": pw}, expected=401)
    rotated = a.call("account/recovery/code", {"password": changed["password"]})["recovery_code"]
    assert len(rotated) == 43 and rotated != replacement
    b.call("auth/recover", {"key": replacement}, expected=401)
    b.call("auth/register", dict(login="qa_other", password=pw))
    print("File recovery, old key and session revocation, password change and key reissue passed")
    with sqlite3.connect(database) as db:
        db.execute("INSERT INTO tariffs(name,duration_days,group_id,price_minor,max_ips) VALUES('QA',3,1,100,2)")
        db.execute("UPDATE trial_offers SET tariff_id=2,is_enabled=1 WHERE id=1")
        if "QA_XUI_TOKEN_FILE" in os.environ:
            auth = Path(os.environ["QA_XUI_TOKEN_FILE"]).read_text().split(":", 1)[1].strip()
            db.execute("""INSERT INTO servers(name,host,port,web_base_path,login,password,protocol,api_token,panel_version,selected_inbound_ids)
                       VALUES('Local','127.0.0.1',19245,'/qa/','','','http',?,'3.12.0','[1]')""", (auth,))
            db.execute("INSERT INTO server_groups VALUES(1,1)")
            db.execute("UPDATE tariffs SET traffic_limit_gb=1 WHERE id=2")
    if "QA_XUI_TOKEN_FILE" not in os.environ:
        a.call("trials/1/activate", {}, idem="offline", expected=503)
        assert not a.call("subscriptions")["items"]
        with sqlite3.connect(database) as db:
            assert not db.execute("SELECT 1 FROM trial_activations").fetchone()
            for sid in (11, 12):
                db.execute("""INSERT INTO servers(id,name,host,port,web_base_path,login,password,protocol)
                           VALUES(?,?,'127.0.0.1',?,'/qa/','','','http')""", (sid, str(sid), sid))
                db.execute("INSERT INTO server_groups VALUES(?,1)", (sid,))
    assert a.call("trial-offers")["offers"][0]["eligible"]
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        results = list(pool.map(lambda _: a.call("trials/1/activate", {}, idem="user-1-activation"), range(8)))
    assert len({r["key_id"] for r in results}) == 1
    assert len(a.call("subscriptions")["items"]) == 1
    assert not a.call("trial-offers")["offers"][0]["eligible"]
    b.call("subscriptions/1", expected=404)
    b.call("subscriptions/1/access", expected=404)
    b.call("subscriptions/1/rename", {"name": "other"}, expected=404, idem="b-rename")
    a.call("subscriptions/1/rename", {"name": "phone"}, idem="rename")
    assert a.call("subscriptions/1")["name"] == "phone"
    for path in ["subscriptions/1/history", "payments", "balance", "catalog", "help", "referrals"]:
        a.call(path)
    print("Web, CSRF, password rotation, Telegram HMAC, ownership, 8 concurrent trial requests passed")
    if "QA_XUI_TOKEN_FILE" in os.environ:
        assert a.call("subscriptions/1")["state"] == "active", results[0]["state"]
        old = a.call("subscriptions/1/access")
        t = old["client_import_url"].split("token=")[1]
        assert a.call("client-import/resolve", {"token": t, "client": "happ"})["url"] == old["url"]
        replace = a.call("subscriptions/1/replace", {"server_id": 1}, idem="replace")
        assert replace == a.call("subscriptions/1/replace", {"server_id": 1}, idem="replace")
        assert old["url"] != a.call("subscriptions/1/access")["url"]
        print("3x-ui creation, signed client handoff, replacement and replay passed")
        with sqlite3.connect(database) as db:
            db.execute("UPDATE settings SET value='1' WHERE key='referral_enabled'")
            db.execute("UPDATE settings SET value='balance' WHERE key='referral_reward_type'")
            db.execute("UPDATE users SET personal_balance=500 WHERE id=(SELECT user_id FROM vpn_keys WHERE id=1)")
        quote = a.call("quotes", {"purpose":"key_renewal", "key_id":1, "payment_type":"balance", "tariff_id":2}, idem="quote-renew")
        body = {"quote_id":quote["quote_id"]}
        order = a.call("orders",body,idem="renew-key")
        assert order["fulfillment_status"] == "completed" and order["status"] == "paid"
        assert a.call("orders",body,idem="renew-key")["order_id"] == order["order_id"]
        assert a.call("subscriptions/1")["traffic"]["limit_bytes"] == 2147483648
        with sqlite3.connect(database) as db:
            assert db.execute("SELECT personal_balance FROM users JOIN vpn_keys ON vpn_keys.user_id=users.id WHERE vpn_keys.id=1").fetchone() == (400,)
        print("Balance renewal, cumulative quota and duplicate order passed")
        current = a.call("subscriptions/1/access")["url"]
        assert a.call("subscription-imports", {"url": current})["key_ids"] == [1]
        assert b.call("subscription-imports", {"url": current}, expected=409)["code"] == "subscription_owned"
        a.call("subscription-imports", {"url": "https://example.invalid/s/abc"}, expected=404)
        sub = secrets.token_hex(16)
        panel_name = "external_" + secrets.token_hex(8)
        client = {"email": panel_name, "subId": sub, "limitIp": 2, "enable": True,
                  "totalGB": 1073741824, "expiryTime": int(time.time() + 86400) * 1000}
        with urlopen(Request("http://127.0.0.1:19245/qa/panel/api/clients/add",
                             json.dumps({"client": client, "inboundIds": [1]}).encode(),
                             {"Authorization": "Bearer " + auth, "Content-Type": "application/json"})) as r:
            assert json.load(r)["success"]
        url = current.rsplit("/", 1)[0] + "/" + sub
        assert a.call("subscription-imports", {"url": url}, expected=409)["code"] == "action_unavailable"
        attached = b.call("subscription-imports", {"url": url})
        assert attached == {"state": "completed", "key_ids": [2], "groups": []}, attached
        assert b.call("subscription-imports", {"url": url}) == attached
        assert b.call("subscriptions/2/access")["url"] == url
        with sqlite3.connect(database) as db:
            name, limit = db.execute("SELECT panel_email, traffic_limit FROM vpn_keys WHERE id=2").fetchone()
            assert name.startswith("site_") and limit == 1073741824
        print("Import of external client, identity rename, ownership checks and repeat passed")
        with sqlite3.connect(database) as db:
            db.execute("INSERT INTO tariff_groups(id,name,subscription_parent_group_id) VALUES(2,'addon',1)")
            db.execute("INSERT INTO tariffs(id,name,duration_days,group_id) VALUES(3,'extra',7,2)")
            # Recreate a pre-upgrade account with two keys to test legacy management.
            db.execute("UPDATE vpn_keys SET tariff_id=3,user_id=(SELECT user_id FROM vpn_keys WHERE id=1) WHERE id=2")
        assert [x["id"] for x in a.call("subscriptions/2/host-candidates")["hosts"]] == [1]
        b.call("subscriptions/2/host", {"host_id": 1}, idem="bind", expected=404)
        bind = a.call("subscriptions/2/host", {"host_id": 1}, idem="bind")
        assert bind["ok"] and a.call("subscriptions/2/host", {"host_id": 1}, idem="bind") == bind
        with sqlite3.connect(database) as db:
            status = db.execute("SELECT state FROM subscription_composition_sync WHERE host_key_id=1").fetchone()
            assert status == ("synced",), status
        print("3x-ui composition, ownership and replay passed")
    else:
        # A new draft is protected, but a key left behind by a server removal
        # can be discarded without contacting either panel or resetting the trial.
        kid = b.call("trials/1/activate", {}, idem="trial-detach")["key_id"]
        route = f"subscriptions/{kid}"
        assert not b.call(route)["actions"]["key.delete"]["allowed"]
        b.call(route + "/delete", {}, expected=409, idem="draft-delete")
        with sqlite3.connect(database) as db:
            db.execute("UPDATE payments SET fulfillment_status='completed' WHERE vpn_key_id=?", (kid,))
            db.execute("INSERT INTO rust_detached_keys VALUES(?, 'old_client', 'old_sub')", (kid,))
        item = b.call(route)
        assert item["detached"] and item["actions"]["key.delete"]["allowed"]
        assert item["actions"]["key.configure.start"]["allowed"]
        a.call(route + "/delete", {}, expected=404, idem="foreign-delete")
        with sqlite3.connect(database) as db:
            db.execute("UPDATE vpn_keys SET expires_at=datetime('now','-1 day') WHERE id=?", (kid,))
        assert b.call(route)["state"] == "expired"
        deleted = b.call(route + "/delete", {}, idem="owner-delete")
        assert deleted["deleted"] and b.call(route + "/delete", {}, idem="owner-delete") == deleted
        b.call(route, expected=404)
        assert not b.call("trial-offers")["offers"][0]["eligible"]
        with sqlite3.connect(database) as db:
            assert not db.execute("SELECT 1 FROM rust_detached_keys WHERE key_id=?", (kid,)).fetchone()
            assert db.execute("SELECT count(*) FROM payments WHERE vpn_key_id IS NULL AND purpose='trial' AND status='paid'").fetchone()==(1,)
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
        print("Detached deletion, draft protection, owner checks, trial history and replay passed")
        subscription_formats(a, database)
        # The panel fixture has stopped. An expired key must not need a live client.
        with sqlite3.connect(database) as db:
            db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('device_limit_mode','hwid')")
        assert a.call("subscriptions/1")["devices_available"]
        with sqlite3.connect(database) as db:
            db.execute("UPDATE vpn_keys SET expires_at=datetime('now','-1 minute') WHERE id=1")
        item = a.call("subscriptions/1")
        assert item["state"] == "expired" and not item["devices_available"]
        devices = "subscriptions/1/devices"
        b.call(devices, expected=404)
        assert a.call(devices) == {"devices": [], "expired": True, "can_renew": True}
        assert a.call(devices + "/1/delete", {}, expected=409, idem="expired-hwid")["code"] == "action_unavailable"
        print("Expired devices, ownership and stale removal without 3x-ui passed")
        with sqlite3.connect(database) as db:
            db.execute("""INSERT INTO payments(user_id,order_id,payment_type,status,paid_at,purpose,description,charge_amount,charge_currency,nominal_amount_minor,payable_amount_minor)
                SELECT user_id,'legacy','yookassa_qr','pending',NULL,'balance_topup','QA','12.50','RUB',1250,1250 FROM vpn_keys WHERE id=1""")
            db.execute("""INSERT INTO payment_provider_orders(order_id,provider_id,payment_type,provider_payment_id,payment_url)
                VALUES('legacy','yookassa_qr','yookassa_qr','old','https://checkout.invalid')""")
        a.call("quotes", {"purpose":"key_renewal", "key_id":1, "payment_type":"yookassa_qr", "tariff_id":2}, expected=409, idem="removed-method")
        for path, body in [("orders/legacy", None), ("orders/legacy/check", {}), ("orders/legacy/method", {"payment_type":"yookassa_qr"})]:
            order = a.call(path,body)
            assert order["presentation"]=="unavailable" and not order["can_check"] and not order["payment_url"]
        assert a.call("orders/legacy/cancel", {})["status"]=="canceled"
        print("Retired provider blocked, legacy URL hidden and local cancellation passed")
    return a


def main():
    with tempfile.TemporaryDirectory() as work:
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        config = {"bot_token": bot, "admin_ids": [1], "language": "ru", "database": "data/vpn_bot.db",
                  "telegram_api": ["https://api.telegram.org"], "telegram_oauth": ["https://oauth.telegram.org"],
                  "web_origin": origin, "web_port": port}
        Path(work, "rust-config.json").write_text(json.dumps(config))
        for attempt in range(2):
            process = subprocess.Popen([str(Path(sys.argv[1]).resolve()), "--offline"], cwd=work)
            try:
                for _ in range(150):
                    if process.poll() is not None:
                        raise RuntimeError("exited before readiness")
                    try:
                        with urlopen(base + "/health", timeout=1) as r:
                            assert json.load(r)["ready"]
                        break
                    except OSError:
                        time.sleep(.1)
                if not attempt:
                    a = exercise(base, Path(work, "data/vpn_bot.db"))
                else:
                    assert a.call("subscriptions/1")["name"] == "phone"
                    with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                        default,custom=db.execute("SELECT buttons_default,buttons_custom FROM pages WHERE page_key='main'").fetchone()
                        def label(raw):
                            return next(b["label"] for b in json.loads(raw) if b["id"]=="btn_my_keys")
                        assert label(default)=="🔑 Подписка" and label(custom)=="Test custom"
                    print("Restart preserved account, session, subscription and custom labels while upgrading defaults")
            finally:
                process.terminate()
                process.wait(timeout=15)
            if not attempt:
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    db.execute("DELETE FROM settings WHERE key='rust_subscription_labels'")
                    raw=json.loads(db.execute("SELECT buttons_default FROM pages WHERE page_key='main'").fetchone()[0])
                    item=next(b for b in raw if b["id"]=="btn_my_keys")
                    item["label"]="🔑 Подписки"
                    original=json.dumps(raw)
                    item["label"]="Test custom"
                    db.execute("UPDATE pages SET buttons_default=?,buttons_custom=? WHERE page_key='main'",(original,json.dumps(raw)))


if __name__ == "__main__":
    main()
