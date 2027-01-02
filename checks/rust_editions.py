"""Two local processes, private fixtures. No production transport or credentials."""
import concurrent.futures
import json
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.request import urlopen
from rust_smoke import bot, Browser, origin
from rust_telegram import Telegram, screen, incoming, outgoing

clients = {}

class Panel(BaseHTTPRequestHandler):
    def log_message(self,*args): pass
    def do_GET(self):
        path = self.path.rsplit("/",1)[-1]
        if path=="list":
            obj=[dict(id=i,enable=True,protocol="vless") for i in [1,2]]
        elif "/list/paged?" in self.path:
            obj=dict(total=len(clients),items=[dict(x["client"],inboundIds=x["inboundIds"]) for x in clients.values()])
        elif "/traffic/" in self.path: obj={"up":12,"down":50}
        elif "/get/" in self.path:
            if path==getattr(self.server,"unreadable",None):
                self.server.unreadable=None
                self.send_error(503)
                return
            obj=clients.get(path)
        elif path=="add":
            obj=json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert obj["inboundIds"]==[1]
            clients[obj["client"]["email"]]=obj
            if getattr(self.server,"lose_confirmation",False):
                self.server.unreadable=obj["client"]["email"]
        elif "/del/" in self.path: obj=clients.pop(path)
        elif path=="all": obj={"subEnable":True,"subURI":"https://vpn.test/plain/"}
        else: obj={}
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(dict(success=True,obj=obj)).encode())
    do_POST=do_GET

def wait(test):
    for _ in range(120):
        if test(): return
        time.sleep(.1)
    raise AssertionError("timed out")

@contextmanager
def process(root,live=False):
    cfg=json.loads((root/"rust-config.json").read_text())
    base="http://127.0.0.1:"+str(cfg["web_port"])
    proc=subprocess.Popen([binary] if live else [binary,"--offline"],cwd=root)
    try:
        def ready():
            assert proc.poll() is None
            try:
                with urlopen(base+"/health") as r: return json.load(r)["ready"]
            except OSError: return False
        wait(ready)
        yield Browser(base)
    finally:
        proc.terminate()
        proc.wait(timeout=10)

def make(root,edition,language="ru"):
    root.mkdir()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1",0))
        port=sock.getsockname()[1]
    cfg={"bot_token":bot if edition=="commercial" else "543210:test","admin_ids":[1],"language":language,"database":"data/vpn_bot.db",
         "telegram_api":["https://api.telegram.org"],"telegram_oauth":["https://oauth.telegram.org"],"web_origin":origin,"web_port":port}
    if edition=="free": cfg["edition"]=edition
    (root/"rust-config.json").write_text(json.dumps(cfg))
    subprocess.run([binary,"--check"],cwd=root,check=True)
    file=root/cfg["database"]
    with sqlite3.connect(file) as db:
        db.execute("""INSERT INTO servers(name,host,port,web_base_path,login,password,protocol,api_token,panel_version,selected_inbound_ids)
                   VALUES('Local','127.0.0.1',?,'/qa/','','','http','fixture','3.12.0','[1]')""",(panel.server_port,))
        db.execute("INSERT INTO server_groups VALUES(1,1)")
        if edition=="free": db.execute("UPDATE tariffs SET traffic_limit_gb=1,max_ips=2,duration_days=3 WHERE id=2")
        else: db.execute("INSERT INTO tariffs(name,duration_days,group_id,price_minor,max_ips) VALUES('QA',3,1,100,2)")
    return file

def login(a, name):
    return a.call("auth/register",dict(login=name,password="test-password-123"))["account_id"]

def exercise(root):
    f=make(root/"free","free")
    c=make(root/"paid","commercial")
    with process(root/"paid") as paid, process(root/"free") as free:
        assert paid.call("bootstrap")["edition"]=="commercial"
        assert not free.call("bootstrap")["features"]["payments"]
        uid=login(free,"free_user")
        assert free.call("me")["account_id"]==uid
        for client in (paid,free):
            assert client.call("bootstrap")["auth"] == {"password_recovery_available": True, "recovery_file": True}
            for path in ["auth/telegram","auth/email/request","auth/otp/request","auth/otp/verify","auth/password/reset","account/contact"]:
                client.call(path,{},expected=404)
        for route in ["orders","quotes","trials/1/activate","balance/topups","promotions/activate","subscription-imports"]:
            free.call(route,{},expected=404)
        for route in ["payments","balance","catalog","trial-offers","referrals","subscriptions/1/history"]:
            free.call(route,expected=404)
        with concurrent.futures.ThreadPoolExecutor(5) as pool:
            result=list(pool.map(lambda _:free.call("subscriptions/free",{}),range(5)))
        assert len({k["id"] for k in result})==len(clients)==1
        assert all(k.startswith("free_wtpn_") for k in clients)
        free.call("subscriptions/1/replace",{"server_id":1},idem="replace")
        assert len(clients)==1 and next(iter(clients.values()))["client"]["totalGB"]==1073741824-62
        sub=free.call("subscriptions/1")
        assert sub["traffic"]["used_bytes"]==62 and sub["expires_at"]==result[0]["expires_at"]
        with sqlite3.connect(f) as db:
            for table in ["payments","balance_operations","trial_activations"]:
                assert db.execute("SELECT count(*) FROM "+table).fetchone()==(0,)
            db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('donate_on','1'),('donate_url','https://donate.test/')")
        # A pre-upgrade Telegram link must never leak into the web button.
        donation=free.call("bootstrap")["donation"]
        assert not donation["enabled"] and not donation["url"]
        with sqlite3.connect(f) as db:
            db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('donate_web_url','https://web.test/')")
        assert free.call("bootstrap")["donation"]["url"]=="https://web.test/"
        with sqlite3.connect(f) as db:
            db.execute("UPDATE settings SET value='0' WHERE key='donate_on'")
        assert not free.call("bootstrap")["donation"]["enabled"]
        with sqlite3.connect(f) as db:
            db.execute("DELETE FROM settings WHERE key IN ('donate_url','donate_web_url')")
        print("Concurrent issuance, edition isolation, replacement, quota and donation passed")
        pid=login(paid,"paid_user")
        with sqlite3.connect(c) as db:
            db.execute("UPDATE settings SET value='1' WHERE key='referral_enabled'")
            db.execute("UPDATE settings SET value='balance' WHERE key='referral_reward_type'")
            db.execute("UPDATE users SET personal_balance=500 WHERE id=?",(pid,))
        quote=paid.call("quotes",dict(purpose="key_purchase",tariff_id=2,payment_type="balance"),idem="quote1")
        order=paid.call("orders",{"quote_id":quote["quote_id"]},idem="order1")
        assert order["status"]=="paid"
        print("Commercial purchase without Telegram passed")
        for dbfile, user in [(c,pid),(f,uid)]:
            with sqlite3.connect(dbfile) as db:
                assert db.execute("SELECT last_subscription_at FROM users WHERE id=?", (user,)).fetchone()[0] > 0
                assert not db.execute("SELECT 1 FROM sqlite_master WHERE name IN ('mail_queue','contact','otp','mail_runs')").fetchall()
        return free

def telegram(root,authenticated):
    dbfile=root/"data/vpn_bot.db"
    with ThreadingHTTPServer(("127.0.0.1",0),Telegram) as fixture:
        threading.Thread(target=fixture.serve_forever,daemon=True).start()
        path=root/"rust-config.json"
        cfg=json.loads(path.read_text())
        cfg["telegram_api"]=["http://127.0.0.1:"+str(fixture.server_port)]
        cfg["bot_token"]="123456:test"
        path.write_text(json.dumps(cfg))
        with process(root,True) as browser:
            def message(i,value):
                incoming.put({"update_id":i,"message":{"message_id":i,"from":{"id":1},"chat":{"id":1,"type":"private"},"text":value}})
                return outgoing.get(timeout=10)[1]
            _,home=screen(1,17,"/start")
            assert "free" in home and "cmd_buy" not in home and "admin_panel" not in home
            for i,cmd in enumerate(["cmd_trial","cmd_buy","activate:1","cmd_balance_topup","pay:1:2:stars","extra:1:traffic","admin_payments"]):
                assert "free" in screen(2+i,17,cmd)[1]
            assert "admin_free" in screen(10,1,"/admin")[1]
            assert "admin_donate" in screen(11,1,"admin_bot_settings")[1]
            tg="https://t.me/tribute/app?startapp=example"
            web="https://support.example.test/donate?id=12&source=web"
            def menu_urls(i):
                return {v.get("url") for v in screen(i,17,"/start")[1].values()}
            def website():
                return browser.call("bootstrap")["donation"]
            labels=screen(120,1,"admin_donate")[1]
            assert all("admin_donate:edit:"+k in labels for k in ("donate_url","donate_web_url","donate_title"))
            screen(121,1,"admin_donate:edit:donate_url")
            message(122,tg)
            assert tg in menu_urls(123) and not website()["enabled"] and not website()["url"]
            screen(124,1,"admin_donate:edit:donate_web_url")
            message(125,web)
            urls=menu_urls(126)
            assert tg in urls and web not in urls and website()["url"]==web
            screen(127,1,"admin_donate:clear:donate_url")
            assert tg not in menu_urls(128) and website()["url"]==web
            screen(129,1,"admin_donate:edit:donate_url")
            message(130,tg)
            screen(131,1,"admin_donate:clear:donate_web_url")
            assert tg in menu_urls(132) and not website()["enabled"] and not website()["url"]
            screen(133,1,"admin_donate:toggle")
            screen(134,1,"admin_donate:edit:donate_web_url")
            message(135,web)
            assert tg not in menu_urls(136) and not website()["enabled"]
            screen(137,1,"admin_donate:toggle")
            assert tg in menu_urls(138) and website()["url"]==web
            screen(139,1,"admin_donate:toggle")
            assert "admin_free:edit:max_ips" in screen(16,1,"admin_free")[1]
            screen(17,1,"admin_free:toggle:free_enabled")
            assert "приостановлена" in screen(18,17,"free")[0]
            screen(19,1,"admin_free:toggle:free_enabled")
            assert not any(k.startswith("admin_email") for k in screen(20,1,"admin_bot_settings")[1])
            assert not any("web_app" in b for b in home.values())
            assert any(b.get("url")==origin for b in home.values()), home
            browser=authenticated
            link=browser.call("account/telegram/link",{})
            args=link["telegram_url"].split("?start=")[1]
            buttons=screen(22,17,"/start "+args)[1]
            screen(23,17,next(k for k in buttons if k.startswith("link:confirm:")))
            browser.call("account/telegram/link/finish",{"token":link["token"],"telegram_id":17})
            assert browser.call("me")["credentials"]["login"]=="free_user"
            assert browser.call("subscriptions/free",{})["id"]==1
            text,buttons=screen(24,17,"cmd_my_keys")
            assert "FREE WTPN" in text and "renew:1" not in buttons and "replace:1" in buttons, (text,buttons)
            print("Telegram FREE, old callbacks, independent Telegram and web donations, Telegram linking and shared key passed")
            assert not browser.call("subscriptions/1")["actions"]["key.delete"]["allowed"]
            browser.call("subscriptions/1/delete",{},expected=409,idem="active-delete")
            with sqlite3.connect(dbfile) as db:
                db.execute("INSERT INTO rust_detached_keys SELECT id,panel_email,sub_id FROM vpn_keys WHERE id=1")
                db.execute("UPDATE vpn_keys SET server_id=NULL,panel_email=NULL,sub_id=NULL WHERE id=1")
            assert browser.call("subscriptions/1")["actions"]["key.delete"]["allowed"]
            assert "delete:1" in screen(48,17,"cmd_my_keys")[1]
            _,ask=screen(49,17,"delete:1")
            assert "key:1" in ask and any(x.startswith("delete_ok:1:") for x in ask)
            assert "delete:1" in screen(50,17,"key:1")[1]
            _,ask=screen(51,17,"delete:1")
            proof=next(x for x in ask if x.startswith("delete_ok:1:"))
            screen(52,17,proof)
            assert not browser.call("subscriptions")["items"]
            with sqlite3.connect(dbfile) as db:
                assert not db.execute("SELECT 1 FROM rust_detached_keys WHERE key_id=1").fetchone()
                assert not db.execute("PRAGMA foreign_key_check").fetchall()
            print("FREE active key protected, detached key confirmation, cancel and delete passed")
            assert "admin_cleanup:open" in screen(53,1,"admin_bot_settings")[1]
            text,buttons=screen(54,1,"admin_cleanup:open")
            assert "Включена" in text and "бессрочных" in text and "365 сут." in buttons["admin_cfg:open:5"]["text"]
            screen(58,1,"admin_cfg:set:4:0")
            for i,field,value in [(59,5,"45"),(61,6,"2")]:
                assert "admin_cleanup:open" in screen(i,1,f"admin_cfg:open:{field}")[1]
                assert "Сохранено" in message(i+1,value)["text"]
            with sqlite3.connect(dbfile) as db:
                candidate=db.execute("INSERT INTO users(telegram_id,created_at,last_activity_at) VALUES(9045,datetime('now','-46 days'),unixepoch())").lastrowid
                recent=db.execute("INSERT INTO users(telegram_id,created_at,last_activity_at) VALUES(9031,datetime('now','-31 days'),1)").lastrowid
            preview=screen(63,1,"admin_cleanup:preview")[0]
            assert f"ID {candidate} ·" in preview and f"ID {recent} ·" not in preview,preview
            assert "Журнал очистки" in screen(64,1,"admin_cleanup:journal")[0]
            with sqlite3.connect(dbfile) as db:
                assert db.execute("SELECT COUNT(*) FROM users WHERE id IN (?,?)",(candidate,recent)).fetchone()==(2,)
                assert db.execute("SELECT value FROM settings WHERE key='account_cleanup_interval'").fetchone()==("2",)
            print("FREE cleanup menu, annual default, interval, 45-day cutoff and read-only preview passed")
        fixture.shutdown()


def english_bot(root,edition):
    database=make(root,edition,"en")
    with ThreadingHTTPServer(("127.0.0.1",0),Telegram) as fixture:
        threading.Thread(target=fixture.serve_forever,daemon=True).start()
        path=root/"rust-config.json"
        cfg=json.loads(path.read_text())
        cfg.update(bot_token="123456:test",telegram_api=["http://127.0.0.1:"+str(fixture.server_port)])
        path.write_text(json.dumps(cfg))
        if edition=="free":
            with sqlite3.connect(database) as db:
                db.execute("UPDATE settings SET value='❤️ Поддержать проект' WHERE key='donate_title'")
                db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('donate_on','1'),('donate_url','https://donate.test/')")
        with process(root,True) as browser:
            assert browser.call("ui/settings")["language"]=="en"
            welcome,home=screen(101,27,"/start")
            assert "Help" in home["cmd_help"]["text"]
            empty,buttons=screen(102,27,"cmd_my_keys")
            assert "subscription" in empty.lower()
            if edition=="commercial":
                assert "Welcome" in welcome and "Buy subscription" in home["cmd_buy"]["text"]
            else:
                assert home["free"]["text"]==buttons["free"]["text"]=="🔑 Get subscription"
                assert home["cmd_my_keys"]["text"]=="📱 My subscription"
                assert "🌐 Personal account" in home and "❤️ Support the project" in home
                assert "free subscription" in screen(103,27,"cmd_help")[0]
                with sqlite3.connect(database) as db:
                    db.execute("UPDATE settings SET value='0' WHERE key='free_enabled'")
                assert "paused" in screen(104,27,"free")[0]
                with sqlite3.connect(database) as db:
                    db.execute("UPDATE settings SET value='1' WHERE key='free_enabled'")
                screen(105,27,"free")
                card,actions=screen(106,27,"cmd_my_keys")
                assert "Status" in card and "Traffic" in card and "history" not in card and "Devices" in card, card
                assert not any("а"<=ch.lower()<="я" for ch in card+str(actions)), (card,actions)
        fixture.shutdown()
    print(edition,"English user menus, settings and subscription checks passed")


def web_trials(root):
    file=make(root,"commercial")
    with sqlite3.connect(file) as db:
        db.execute("UPDATE trial_offers SET tariff_id=2,is_enabled=1 WHERE id=1")
        db.execute("UPDATE tariffs SET duration_days=1,traffic_limit_gb=1 WHERE id=2")
        db.execute("UPDATE servers SET port=1")
    route="trials/1/activate"
    with process(root) as browser:
        legacy=login(browser,"legacy_web")
        draft=browser.call(route,{},idem="legacy")
        assert not draft["ok"] and draft["state"]=="retryable_failure"
        kid=draft["key_id"]
        item=browser.call(f"subscriptions/{kid}")
        assert item["access_status"]=="pending" and item["expires_at"] is None
        assert not item["actions"]["key.renew.start"]["allowed"]
        with sqlite3.connect(file) as db:
            assert db.execute("SELECT used_trial FROM users WHERE id=?",(legacy,)).fetchone()==(0,)
            assert db.execute("SELECT fulfillment_status,fulfilled_at FROM payments").fetchone()==("pending",None)
            # Old release, server full before the first configure operation was saved.
            db.execute("DELETE FROM server_capacity_reservations")
            db.execute("DELETE FROM account_operations WHERE kind='key.configure'")
            db.execute("UPDATE vpn_keys SET created_at=datetime('now','-27 hours'),expires_at=datetime('now','-3 hours')")
            db.execute("UPDATE trial_activations SET activated_at=datetime('now','-27 hours')")
            db.execute("UPDATE payments SET fulfillment_status='completed',fulfilled_at=datetime('now','-27 hours')")
            db.execute("UPDATE users SET used_trial=1 WHERE id=?",(legacy,))
            db.execute("UPDATE servers SET port=?",(panel.server_port,))
        # POST succeeds, then the panel times out before WTPN can verify the client.
        lost=Browser(browser.base)
        uid=login(lost,"lost_web")
        panel.lose_confirmation=True
        pending=lost.call(route,{},idem="retry")
        panel.lose_confirmation=False
        assert not pending["ok"] and pending["state"]=="retryable_failure"
        with sqlite3.connect(file) as db:
            req=json.loads(db.execute("SELECT request_json FROM account_operations WHERE kind='key.configure' AND user_id=?",(uid,)).fetchone()[0])
        record=clients[req["email"]]
        retry=lost.call(route,{},idem="retry")
        assert retry["state"]=="ready" and retry["key_id"]==pending["key_id"]
        assert clients[req["email"]] is record
        assert lost.call("subscriptions/%s/access"%retry["key_id"])["url"].endswith(req["sub"])
        assert not lost.call(route,{},idem="another")["ok"]
        with sqlite3.connect(file) as db:
            db.execute("UPDATE servers SET max_users=1")
        hourly=Browser(browser.base)
        hour_user=login(hourly,"hour_web")
        hourly.call(route,{},idem="hour",expected=503)
        assert not hourly.call("subscriptions")["items"] and hourly.call("trial-offers")["offers"][0]["eligible"]
        with sqlite3.connect(file) as db:
            db.execute("UPDATE servers SET max_users=0")
            db.execute("UPDATE tariffs SET duration_unit='hour',duration_value=1 WHERE id=2")
        h=hourly.call(route,{},idem="hour")["key_id"]
        assert hourly.call(f"subscriptions/{h}")["state"]=="awaiting_first_use"
    with ThreadingHTTPServer(("127.0.0.1",0),Telegram) as fixture:
        threading.Thread(target=fixture.serve_forever,daemon=True).start()
        path=root/"rust-config.json"
        cfg=json.loads(path.read_text())
        cfg["telegram_api"]=["http://127.0.0.1:"+str(fixture.server_port)]
        cfg["bot_token"]="123456:test"
        path.write_text(json.dumps(cfg))
        with process(root,True), sqlite3.connect(file) as db:
            wait(lambda: db.execute("SELECT server_id FROM vpn_keys WHERE id=?",(kid,)).fetchone()==(1,))
            email,sub,left=db.execute("SELECT panel_email,sub_id,unixepoch(expires_at)-unixepoch() FROM vpn_keys WHERE id=?",(kid,)).fetchone()
            assert 86340<left<=86400 and clients[email]["client"]["subId"]==sub
            assert db.execute("SELECT count(*) FROM trial_activations WHERE user_id=?",(legacy,)).fetchone()==(1,)
            assert db.execute("SELECT used_trial FROM users WHERE id=?",(uid,)).fetchone()==(1,)
            assert not db.execute("SELECT 1 FROM payments WHERE fulfillment_status<>'completed' OR fulfilled_at IS NULL").fetchone()
            assert not db.execute("SELECT 1 FROM server_capacity_reservations").fetchone()
            db.execute("UPDATE vpn_keys SET panel_term_checked_at=unixepoch()-720 WHERE id=?",(h,))
            db.commit()
            text,buttons=screen(4001,1,f"admin_k:card:{hour_user}:{h}")
            assert f"admin_k:show:{hour_user}:{h}" in buttons, text
            assert any("url" in b for b in screen(4002,1,f"admin_k:show:{hour_user}:{h}")[1].values())
            old=clients.pop(email)["client"]
            browser.call(f"subscriptions/{kid}/access",expected=503)
            db.execute("UPDATE vpn_keys SET traffic_used=8192 WHERE id=?",(kid,))
            db.commit()
            repair=f"admin_k:repair:{legacy}:{kid}"
            assert repair in screen(4003,1,f"admin_k:card:{legacy}:{kid}")[1]
            clients["renamed"]=dict(client=dict(old,email="renamed"),inboundIds=[1])
            assert "другая привязка" in screen(4010,1,repair)[0] and email not in clients
            clients.pop("renamed")
            assert "восстановлен" in screen(4011,1,repair)[0]
            current=clients[email]["client"]
            assert current["subId"]==sub and current["expiryTime"]==old["expiryTime"]
            assert current["totalGB"]==old["totalGB"]-8192
            assert "уже есть" in screen(4012,1,repair)[0] and clients[email]["client"] is current
            clients.pop(email)
            db.execute("UPDATE vpn_keys SET expires_at=datetime('now','-1 hour') WHERE id=?",(kid,))
            db.commit()
            assert repair not in screen(4013,1,f"admin_k:card:{legacy}:{kid}")[1]
            assert "недоступно" in screen(4014,1,repair)[0] and email not in clients
        fixture.shutdown()
    print("Web trials: outage, replay, capacity, legacy recovery, admin repair, first use and expiry passed")


if __name__=="__main__":
    binary=str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory() as work, ThreadingHTTPServer(("127.0.0.1",0),Panel) as panel:
        threading.Thread(target=panel.serve_forever,daemon=True).start()
        authenticated=exercise(Path(work))
        telegram(Path(work)/"free",authenticated)
        for edition in ("commercial","free"):
            english_bot(Path(work)/("english_"+edition),edition)
        web_trials(Path(work)/"web_trials")
