"""Two local processes, private fixtures. No production transport or credentials."""
import concurrent.futures
import json
import queue
import re
import socket
import socketserver
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import contextmanager
from email import policy, message_from_bytes
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.request import urlopen
from rust_smoke import bot, Browser, origin
from rust_telegram import Telegram, screen, incoming, outgoing

letters = queue.Queue()
clients = {}

class SMTP(socketserver.StreamRequestHandler):
    def handle(self):
        self.wfile.write(b"220 localhost Test\r\n")
        for line in self.rfile:
            if line.startswith(b"DATA"):
                self.wfile.write(b"354 go\r\n")
                raw = b"".join(iter(self.rfile.readline,b".\r\n"))
                msg = message_from_bytes(raw,policy=policy.default)
                assert len(msg.get_all("To"))==1 and not msg["cc"]
                letters.put((msg["To"],msg.get_body(preferencelist=("plain",)).get_content()))
            if line.startswith(b"QUIT"):
                self.wfile.write(b"221 bye\r\n")
                return
            self.wfile.write(b"250 localhost\r\n")

class Panel(BaseHTTPRequestHandler):
    def log_message(self,*args): pass
    def do_GET(self):
        path = self.path.rsplit("/",1)[-1]
        if path=="list":
            obj=[dict(id=i,enable=True,protocol="vless") for i in [1,2]]
        elif "/traffic/" in self.path: obj={"up":12,"down":50}
        elif "/get/" in self.path: obj=clients.get(path)
        elif path=="add":
            obj=json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert obj["inboundIds"]==[1]
            clients[obj["client"]["email"]]=obj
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

def make(root,edition):
    root.mkdir()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1",0))
        port=sock.getsockname()[1]
    cfg={"bot_token":bot if edition=="commercial" else "543210:test","admin_ids":[1],"language":"ru","database":"data/vpn_bot.db",
         "telegram_api":["https://api.telegram.org"],"telegram_oauth":["https://oauth.telegram.org"],"web_origin":origin,"web_port":port}
    if edition=="free": cfg["edition"]=edition
    (root/"rust-config.json").write_text(json.dumps(cfg))
    subprocess.run([binary,"--check"],cwd=root,check=True)
    file=root/cfg["database"]
    with sqlite3.connect(file) as db:
        settings=dict(host="127.0.0.1",port=smtp.server_address[1],tls="mock",enabled=True,timeout=5,rate=600,retries=1)
        settings["from"]="qa@example.test"
        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('mail_options',?)",(json.dumps(settings),))
        db.execute("""INSERT INTO servers(name,host,port,web_base_path,login,password,protocol,api_token,panel_version,selected_inbound_ids)
                   VALUES('Local','127.0.0.1',?,'/qa/','','','http','fixture','3.12.0','[1]')""",(panel.server_port,))
        db.execute("INSERT INTO server_groups VALUES(1,1)")
        if edition=="free": db.execute("UPDATE tariffs SET traffic_limit_gb=1,max_ips=2,duration_days=3 WHERE id=2")
        else: db.execute("INSERT INTO tariffs(name,duration_days,group_id,price_minor,max_ips) VALUES('QA',3,1,100,2)")
    return file

def code(a,mail):
    a.call("auth/otp/request",{"email":mail})
    for _ in range(15):
        recipient,body=letters.get(timeout=8)
        m=re.search(r"\b\d{6}\b",body)
        if m and str(recipient)==mail: return m.group(0)
    raise AssertionError("no code")

def login(a,mail):
    proof=code(a,mail)
    payload=dict(email=mail,code=proof)
    account=a.call("auth/otp/verify",payload)
    assert account["telegram_id"] is None
    Browser(a.base).call("auth/otp/verify",payload,expected=400)
    return account["account_id"]

def exercise(root):
    f=make(root/"free","free")
    c=make(root/"paid","commercial")
    with process(root/"paid") as paid, process(root/"free") as free:
        assert paid.call("bootstrap")["edition"]=="commercial"
        assert not free.call("bootstrap")["features"]["payments"]
        email="free@example.test"
        uid=login(free,email)
        assert free.call("account/contact")["email"]==email
        for route in ["auth/register","orders","quotes","trials/1/activate","balance/topups","promotions/activate","subscription-imports"]:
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
        assert free.call("bootstrap")["donation"]["url"]=="https://donate.test/"
        with sqlite3.connect(f) as db:
            db.execute("UPDATE settings SET value='0' WHERE key='donate_on'")
        assert not free.call("bootstrap")["donation"]["enabled"]
        print("Concurrent issuance, edition isolation, replacement, quota and donation passed")
        pid=login(paid,"paid@example.test")
        with sqlite3.connect(c) as db:
            db.execute("UPDATE settings SET value='1' WHERE key='referral_enabled'")
            db.execute("UPDATE settings SET value='balance' WHERE key='referral_reward_type'")
            db.execute("UPDATE users SET personal_balance=500 WHERE id=?",(pid,))
        quote=paid.call("quotes",dict(purpose="key_purchase",tariff_id=2,payment_type="balance"),idem="quote1")
        order=paid.call("orders",{"quote_id":quote["quote_id"]},idem="order1")
        assert order["status"]=="paid"
        print("Commercial purchase without Telegram passed")
        fresh=Browser(free.base)
        raw=code(fresh,"invalid@example.test")
        fresh.call("auth/otp/request",{"email":"invalid@example.test"},expected=429)
        for _ in range(5): fresh.call("auth/otp/verify",dict(email="invalid@example.test",code="invalid"),expected=400)
        fresh.call("auth/otp/verify",dict(email="invalid@example.test",code=raw),expected=400)
        raw=code(fresh,"expired@example.test")
        with sqlite3.connect(f) as db: db.execute("UPDATE otp SET sent=unixepoch()-601")
        fresh.call("auth/otp/verify",dict(email="expired@example.test",code=raw),expected=400)
        free.call("account/contact",{"action":"preferences","news":True})
        # A previous code must not survive a second request.
        old=code(paid, "changed@example.test")
        with sqlite3.connect(c) as db: db.execute("UPDATE otp SET sent=unixepoch()-61")
        new=code(paid, "changed@example.test")
        if old!=new:
            paid.call("auth/otp/verify",dict(email="changed@example.test",code=old),expected=400)
        paid.call("auth/otp/verify",dict(email="changed@example.test",code=new))
        assert paid.call("account/contact")["email"]=="changed@example.test"
        assert paid.call("subscriptions")["items"]
        paid.call("auth/logout",{})
        assert login(paid,"changed@example.test")==pid
        with sqlite3.connect(c) as db:
            assert db.execute("SELECT COUNT(*) FROM mail_queue WHERE kind='login' AND user_id=?",(pid,)).fetchone()==(1,)
        paid.call("account/contact",{"action":"email"},expected=400)
        with sqlite3.connect(f) as db:
            tag=db.execute("SELECT unsubscribe FROM contact WHERE user_id=?",(uid,)).fetchone()[0]
            db.execute("""INSERT INTO mail_runs(state,channel,material,starts,topic,audience) VALUES('paused','email',?,0,'news','all')""",(json.dumps({"subject":"news","body":"hello"}),))
            db.execute("INSERT INTO mail_queue(user_id,email,kind,priority,campaign) VALUES(?,?,'campaign',2,1)",(uid,email))
            for i in range(6):
                other=db.execute("INSERT INTO users(referral_code) VALUES(?)",("qa"+str(i),)).lastrowid
                addr=f"campaign{i}@example.test"
                db.execute("INSERT INTO contact(user_id,email,news,unsubscribe) VALUES(?,?,1,?)",(other,addr,"opt"+str(i)))
                db.execute("INSERT INTO mail_queue(user_id,email,kind,priority,campaign) VALUES(?,?,'campaign',2,1)",(other,addr))
    with process(root/"free") as a,sqlite3.connect(f) as db:
        assert free.call("subscriptions/1")["id"]==1
        def status(): return db.execute("SELECT state FROM mail_queue WHERE campaign=1 AND user_id=?",(uid,)).fetchone()[0]
        assert status()=="pending"
        a.call("auth/unsubscribe",{"topic":"news","token":"opt5"})
        db.execute("UPDATE mail_runs SET state='running'");db.commit()
        wait(lambda:status()=="accepted")
        db.execute("UPDATE mail_runs SET state='paused'");db.commit()
    with process(root/"free") as a,sqlite3.connect(f) as db:
        assert db.execute("SELECT state FROM mail_runs").fetchone()==("paused",)
        db.execute("UPDATE mail_runs SET state='running'");db.commit()
        wait(lambda:db.execute("SELECT count(*) FROM mail_queue WHERE campaign=1 AND state='pending'").fetchone()==(0,))
        wait(lambda:db.execute("SELECT count(*) FROM mail_queue WHERE campaign=1 AND state='accepted'").fetchone()==(6,))
        assert db.execute("SELECT count(*) FROM mail_queue WHERE campaign=1 AND state='skipped'").fetchone()==(1,)
        delivered=[]
        while not letters.empty():
            recipient,body=letters.get_nowait()
            if "hello" in body:
                assert "/#unsubscribe/news/" in body
                delivered.append(str(recipient))
        assert len(delivered)==len(set(delivered))==6 and "campaign5@example.test" not in delivered
        a.call("auth/unsubscribe",{"topic":"news","token":tag})
        assert not free.call("account/contact")["news"]
        free.call("account/contact",{"action":"all"})
        free.call("me",expected=401)
        print("OTP replay, expiry, retry limits, campaign resume, opt-out and revocation passed")

        login(a,email)
        return a

def telegram(root,authenticated):
    dbfile=root/"data/vpn_bot.db"
    with ThreadingHTTPServer(("127.0.0.1",0),Telegram) as fixture:
        threading.Thread(target=fixture.serve_forever,daemon=True).start()
        path=root/"rust-config.json"
        cfg=json.loads(path.read_text())
        cfg["telegram_api"]=["http://127.0.0.1:"+str(fixture.server_port)]
        cfg["bot_token"]="123456:test"
        path.write_text(json.dumps(cfg))
        with sqlite3.connect(dbfile) as db:
            db.execute("DELETE FROM settings WHERE key='mail_options'")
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
            screen(12,1,"admin_donate:edit:donate_url")
            message(13,"https://support.example.test/donate")
            url=browser.call("bootstrap")["donation"]["url"]
            assert url=="https://support.example.test/donate" and any(v.get("url")==url for v in screen(14,17,"/start")[1].values())
            screen(15,1,"admin_donate:toggle")
            assert not browser.call("bootstrap")["donation"]["enabled"]
            assert "admin_free:edit:max_ips" in screen(16,1,"admin_free")[1]
            screen(17,1,"admin_free:toggle:free_enabled")
            assert "приостановлена" in screen(18,17,"free")[0]
            screen(19,1,"admin_free:toggle:free_enabled")
            assert "admin_email:config" in screen(20,1,"admin_email")[1]
            assert "admin_email:aud:paid" not in screen(21,1,"admin_email:audience")[1]
            # Complete a pre-existing, verified email user's link through both channels.
            browser=authenticated
            link=browser.call("account/telegram/link",{})
            args=link["telegram_url"].split("?start=")[1]
            buttons=screen(22,17,"/start "+args)[1]
            screen(23,17,next(k for k in buttons if k.startswith("link:confirm:")))
            browser.call("account/telegram/link/finish",{"token":link["token"],"telegram_id":17})
            assert browser.call("account/contact")["email"]=="free@example.test"
            assert browser.call("subscriptions/free",{})["id"]==1
            text,buttons=screen(24,17,"free")
            assert "FREE WTPN" in text and "renew:1" not in buttons and "replace:1" in buttons, (text,buttons)
            print("Telegram FREE, old callbacks, donation sync, Telegram linking and shared key passed")
            assert "admin_email:campaigns" in screen(25,1,"/admin")[1]
            assert "admin_email:edit:test" in screen(26,1,"admin_email:campaigns")[1]
            assert "не настроен" in screen(27,1,"admin_email:edit:test")[0]
            # Test a rejected connection without contacting any external SMTP service.
            with sqlite3.connect(dbfile) as db:
                opts=dict(enabled=False,host="127.0.0.1",port=1,tls="tls",timeout=1,rate=600)
                opts["from"]="qa@example.test"
                db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES('mail_options',?)",(json.dumps(opts),))
            assert "Шаг 1" in screen(28,1,"admin_email:new:email")[0]
            assert "Шаг 2" in message(29,"QA subject")["text"]
            view=message(30,"QA content")
            assert "QA subject" in view["text"] and "QA content" in view["text"]
            assert not any(token in str(view) for token in ["admin_email:advanced","admin_email:audience","edit:starts","edit:language","edit:image"])
            screen(31,1,"admin_email:edit:test:draft")
            assert "один адрес" in message(32,"bad email")["text"]
            first=message(33,"admin@example.test")["text"]
            second=outgoing.get(timeout=10)[1]["text"]
            assert "Отправляю только" in first+second and "не подтверждена" in first+second
            assert not browser.call("bootstrap")["auth"]["email_login_available"]
            assert any(k.startswith("admin_email:again:draft:") for k in screen(34,1,"admin_email:edit:test:draft")[1])
            with sqlite3.connect(dbfile) as db:
                assert db.execute("SELECT COUNT(*) FROM mail_runs").fetchone()==(1,)
            with sqlite3.connect(dbfile) as db:
                opts["enabled"]=True
                db.execute("UPDATE settings SET value=? WHERE key='mail_options'",(json.dumps(opts),))
            assert browser.call("bootstrap")["auth"]["email_login_available"]
            _,settings=screen(35,1,"admin_email:config")
            assert set(settings)=={"admin_email:edit:"+x for x in ["host","port","from","username","password"]}|{"admin_email:connect","admin_email:campaigns"}
            screen(36,1,"admin_email:edit:username")
            message(37,"smtp-user")
            screen(38,1,"admin_email:edit:port")
            message(39,"587")
            with sqlite3.connect(dbfile) as db:
                pending=json.loads(db.execute("SELECT value FROM settings WHERE key='smtp_draft_1'").fetchone()[0])
                assert pending["config"]["tls"]=="starttls"
            screen(40,1,"admin_email:edit:port")
            message(41,"1 TLS")
            assert "прежними" in screen(42,1,"admin_email:connect")[0]
            assert browser.call("bootstrap")["auth"]["email_login_available"]
            with sqlite3.connect(dbfile) as db:
                assert json.loads(db.execute("SELECT value FROM settings WHERE key='mail_options'").fetchone()[0])==opts
            screen(43,1,"admin_email:discard")
            title,actions=screen(44,1,"admin_email:draft")
            assert "QA subject" in title and "QA content" in title
            confirm=next(k for k in actions if k.startswith("admin_email:send:"))
            with sqlite3.connect(dbfile) as db:
                assert db.execute("SELECT COUNT(*) FROM mail_runs").fetchone()==(1,)
            assert "admin_email:pause:2" in screen(45,1,confirm)[1]
            assert "admin_email:resume:2" in screen(46,1,"admin_email:pause:2")[1]
            screen(47,1,"admin_email:cancel:2")
            with sqlite3.connect(dbfile) as db:
                assert db.execute("SELECT channel,topic,state FROM mail_runs WHERE id=2").fetchone()==("email","news","cancelled")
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
            assert "Выключена" in text and "бессрочных" in text and "30 сут." in buttons["admin_cfg:open:5"]["text"]
            assert "admin_cfg:set:4:1" in screen(55,1,"admin_cfg:open:4")[1]
            screen(56,1,"admin_cfg:set:4:1")
            assert "Включена" in screen(57,1,"admin_cleanup:open")[0]
            screen(58,1,"admin_cfg:set:4:0")
            for i,field,value in [(59,5,"45"),(61,6,"2")]:
                assert "admin_cleanup:open" in screen(i,1,f"admin_cfg:open:{field}")[1]
                assert "Сохранено" in message(i+1,value)["text"]
            with sqlite3.connect(dbfile) as db:
                candidate=db.execute("INSERT INTO users(telegram_id,last_activity_at) VALUES(9045,unixepoch()-46*86400)").lastrowid
                recent=db.execute("INSERT INTO users(telegram_id,last_activity_at) VALUES(9031,unixepoch()-31*86400)").lastrowid
            preview=screen(63,1,"admin_cleanup:preview")[0]
            assert f"ID {candidate} ·" in preview and f"ID {recent} ·" not in preview,preview
            assert "Журнал очистки" in screen(64,1,"admin_cleanup:journal")[0]
            with sqlite3.connect(dbfile) as db:
                assert db.execute("SELECT COUNT(*) FROM users WHERE id IN (?,?)",(candidate,recent)).fetchone()==(2,)
                assert db.execute("SELECT value FROM settings WHERE key='account_cleanup_interval'").fetchone()==("2",)
            print("FREE cleanup menu, opt-in, interval, 45-day cutoff and read-only preview passed")
        # A local SMTP fixture accepts only the requested test while ordinary mail is disabled.
        with sqlite3.connect(dbfile) as db:
            opts.update(enabled=False,tls="mock",port=smtp.server_address[1])
            db.execute("UPDATE settings SET value=? WHERE key='mail_options'",(json.dumps(opts),))
            db.execute("INSERT INTO mail_queue(email,kind,payload,unique_ref) VALUES(?,'test',?,'test:offline')",
                       ("admin@example.test",json.dumps(dict(subject="Test",body="QA example",test_admin=1))))
            pending=db.execute("INSERT INTO mail_queue(email,kind) VALUES('other@example.test','changed')").lastrowid
        with process(root), sqlite3.connect(dbfile) as db:
            wait(lambda:db.execute("SELECT state FROM mail_queue WHERE unique_ref='test:offline'").fetchone()==("accepted",))
            assert db.execute("SELECT state FROM mail_queue WHERE id=?",(pending,)).fetchone()==("pending",)
            assert "принял тестовое письмо" in outgoing.get(timeout=10)[1]["text"]
            print("Subject/body, approval, SMTP edit isolation, failed connection, test send and receipts passed")


if __name__=="__main__":
    binary=str(Path(sys.argv[1]).resolve())
    with tempfile.TemporaryDirectory() as work, socketserver.ThreadingTCPServer(("127.0.0.1",0),SMTP) as smtp,ThreadingHTTPServer(("127.0.0.1",0),Panel) as panel:
        for service in (smtp,panel):threading.Thread(target=service.serve_forever,daemon=True).start()
        authenticated=exercise(Path(work))
        telegram(Path(work)/"free",authenticated)
