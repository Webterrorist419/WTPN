"""Local loopback Telegram fixture. No external webhook or bot token is used."""
import json
import os
import queue
import secrets
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.request import Request, urlopen


incoming = queue.Queue()
outgoing = queue.Queue()


class Telegram(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def panel(self, result):
        body = json.dumps({"success": True, "obj": result}).encode()
        self.send_response(200)
        self.send_header("Content-Type","application/json")
        self.send_header("Content-Length",str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_DELETE(self):
        assert self.path == "/qa/panel/api/clients/hwids/phone/17"
        self.server.devices.clear()
        self.panel(True)

    def wizard_panel(self):
        path = self.path.split("?",1)[0].split("/",2)[-1]
        path = path.removeprefix("new/")
        if path == "csrf-token":
            return self.panel("local-csrf")
        if path == "login":
            credentials = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert credentials == {"username":"qa-login", "password":"qa|password"}
            assert self.headers["X-CSRF-Token"] == "local-csrf"
            self.server.logged_in = True
            return self.panel(True)
        if self.path.startswith("/token/"):
            authorized = self.headers.get("Authorization") == "Bearer local-api-key"
        else:
            authorized = self.server.logged_in and self.headers.get("X-CSRF-Token") == "local-csrf"
        if not authorized or not self.server.panel_ready:
            self.send_error(403)
            return
        if path == "panel/api/clients/list":
            return self.panel(getattr(self.server, "imports", []))
        if path == "panel/api/clients/list/paged" and getattr(self.server, "imports", None):
            items = [{k:v for k,v in row.items() if k != "tgId"} for row in self.server.imports]
            return self.panel({"total":len(items), "items":items})
        if path == "panel/api/clients/get/client1":
            if self.server.old_removed:
                return self.panel(None)
            return self.panel({"email":"client1","subId":self.server.old_sub,"enable":True,"expiryTime":-3600000,"totalGB":0})
        if path == "panel/api/clients/del/client1":
            self.server.old_removed = True
            return self.panel(True)
        if path == "panel/api/clients/add":
            self.server.new_record = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            return self.panel(True)
        if path.startswith("panel/api/clients/get/"):
            return self.panel(self.server.new_record)
        if path == "panel/api/setting/all":
            return self.panel({"subEnable":True,"subURI":"https://vpn.test/plain/",
                               "subJsonEnable":True,"subJsonURI":"https://vpn.test/json/"})
        values = {
            "panel/api/server/status": {},
            "panel/api/server/getPanelUpdateInfo": {"currentVersion":self.server.panel_version},
            "panel/api/clients/onlines": ["client1", "client2"],
            "panel/api/clients/list/paged": {"total":1,"items":[{"email":"client1","subId":"expected-sub","traffic":{"up":1,"down":1073741824}}]},
            "panel/api/inbounds/list": [{"id":7,"protocol":"vless","remark":"Office","enable":True,"port":443}],
        }
        self.panel(values.get(path,{}))

    def do_GET(self):
        if self.path.startswith(("/token/", "/login-test/")):
            return self.wizard_panel()
        self.panel({})

    def do_POST(self):
        if self.path.startswith(("/token/", "/login-test/")):
            return self.wizard_panel()
        if self.path == "/qa/panel/api/setting/all":
            return self.panel({"subEnable":True,"subURI":"https://vpn.test/plain/",
                               "subJsonEnable":True,"subJsonURI":"https://vpn.test/json/"})
        if self.path.startswith("/qa/"):
            if self.path.endswith("/hwids/phone"):
                self.server.device_reads = getattr(self.server, "device_reads", 0) + 1
            blocked = {"id":18,"deviceModel":"Blocked","blocked":True}
            self.panel(self.server.devices+[blocked] if self.path.endswith("/hwids/phone") else {})
            return
        method = self.path.rsplit("/", 1)[-1]
        data = self.rfile.read(int(self.headers["Content-Length"]))
        args = json.loads(data) if "application/json" in self.headers["Content-Type"] else {}
        result = True
        if method == "getMe":
            result = {"id": 123456, "username": "FixtureBot", "is_bot": True}
        elif method == "getUpdates":
            try:
                result = [incoming.get(timeout=.25)]
            except queue.Empty:
                result = []
        elif method == "createInvoiceLink":
            outgoing.put((method,args))
            result = "https://t.me/$test-" + args["payload"]
        elif method != "answerCallbackQuery":
            outgoing.put((method, args))
            result = {"message_id": 8}
        response = json.dumps({"ok": True, "result": result}).encode()
        try:
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(response)))
            self.end_headers()
            self.wfile.write(response)
        except (BrokenPipeError, ConnectionResetError):
            # A terminated poll must not consume updates intended for the new process.
            if method == "getUpdates" and result:
                incoming.put(result[0])


def update(i, uid, value):
    sender = {"id": uid, "first_name": "<test>", "username": "qa_user"}
    message = {"message_id": i, "from": sender, "chat": {"type": "private", "id": uid}}
    if value.startswith("/"):
        item = {"message": {**message, "text": value}}
    else:
        item = {"callback_query": {"id": str(i), "message": message, "from": sender, "data": value}}
    incoming.put({"update_id": i, **item})


def screen(i, uid, value):
    update(i, uid, value)
    method, response = outgoing.get(timeout=15)
    assert response["chat_id"] == uid
    buttons = [b for row in response["reply_markup"]["inline_keyboard"] for b in row]
    return response["text"], {x.get("callback_data", x.get("text")): x for x in buttons}


def server_setup_test(work,fixture):
    dbfile=Path(work,"data/vpn_bot.db")
    fixture.panel_ready=False
    fixture.logged_in=False
    fixture.old_removed=False
    fixture.old_sub="other-sub"
    fixture.new_record=None
    def step(i,value,typed=False):
        if typed:
            incoming.put({"update_id":i,"message":{"message_id":i,"from":{"id":1},"chat":{"id":1,"type":"private"},"text":value}})
        else:
            update(i,1,value)
        while True:
            method,body=outgoing.get(timeout=15)
            assert "local-api-key" not in str(body) and "qa|password" not in str(body)
            if method=="deleteMessage" or "Проверяю подключение" in body.get("text",""):
                continue
            assert body["chat_id"]==1
            buttons=[b for row in body["reply_markup"]["inline_keyboard"] for b in row]
            return body["text"], {b["callback_data"]:b["text"] for b in buttons if "callback_data" in b}
    def action(buttons,op):
        return next(key for key in buttons if key.startswith("admin_addsrv:"+op+":"))
    host=f"http://127.0.0.1:{fixture.server_port}"
    assert "admin_addserver" in step(900,"admin_servers")[1]
    methods=step(901,"admin_addserver")[1]
    assert {"admin_addsrv:token","admin_addsrv:login"} <= methods.keys()
    text,choices=step(902,"admin_addsrv:token")
    if "1/3" not in text:
        text,_=step(903,action(choices,"group"))
    assert "1/3" in text
    assert "1/3" in step(904,"A",True)[0]
    assert "2/3" in step(905,"QA Token",True)[0]
    assert "2/3" in step(906,"ftp://example.invalid",True)[0]
    text,keys=step(907,"panel.example.org:2053/secret",True)
    assert "3/3" in text and "https://panel.example.org:2053" in text
    assert "2/3" in step(908,action(keys,"back"))[0]
    assert "3/3" in step(909,host+"/token",True)[0]
    text,keys=step(910,"local-api-key",True)
    assert "Не удалось" in text and not any(":save:" in k for k in keys)
    fixture.panel_ready=True
    fixture.panel_version="v3.6.0"
    text,keys=step(911,action(keys,"retry"))
    assert "HWID" in text and not any(":save:" in k for k in keys)
    fixture.panel_version="v3.12.0"
    text,keys=step(924,action(keys,"retry"))
    assert "v3.12.0" in text and "онлайн — 2" in text and "1.00 ГБ" in text, text
    with sqlite3.connect(dbfile) as db:
        assert not db.execute("SELECT id FROM servers WHERE name='QA Token'").fetchone()
    confirm=action(keys,"save")
    title,keys=step(912,confirm)
    assert "Сервер добавлен" in title and "Office" in str(keys)
    select=next(k for k in keys if k.startswith("admin_select:"))
    sid=int(select.split(":")[1])
    assert "☑" in step(913,select)[1][select]
    step(914,f"admin_save:{sid}")
    step(915,confirm)
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT panel_version,web_base_path,selected_inbound_ids FROM servers WHERE name='QA Token'").fetchall()==[("v3.12.0","/token/","[7]")]
        group=db.execute("INSERT INTO tariff_groups(name) VALUES('Setup group')").lastrowid
    step(916,"admin_addserver")
    _,groups=step(917,"admin_addsrv:login")
    assert "1/4" in step(918,next(k for k,v in groups.items() if "Setup group" in v))[0]
    step(919,"QA Login",True)
    assert "3/4" in step(920,host+"/login-test/",True)[0]
    assert "4/4" in step(921,"qa-login",True)[0]
    _,keys=step(922,"qa|password",True)
    assert fixture.logged_in
    assert "Сервер добавлен" in step(923,action(keys,"save"))[0]
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT group_id,selected_inbound_ids FROM server_groups JOIN servers ON server_id=servers.id WHERE name='QA Login'").fetchall()==[(group,"[]")]
    _,keys=step(930,f"admin_field:connection:{sid}")
    step(931,action(keys,"edit_token"))
    step(932,"QA Edited",True)
    step(933,host+"/token",True)
    _,keys=step(934,"local-api-key",True)
    assert "сохранено" in step(935,action(keys,"save"))[0]
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT name,selected_inbound_ids FROM servers WHERE id=?",(sid,)).fetchone()==("QA Edited","[7]")
    def confirm_for(value, prefix):
        title, kb = step(940, value)
        return title, next(k for k in kb if k.startswith(prefix))

    def edit_panel(path):
        _, keys = step(941, f"admin_field:connection:{sid}")
        step(942, action(keys, "edit_token"))
        step(943, "QA Edited", True)
        step(944, host + path, True)
        _, keys = step(945, "local-api-key", True)
        return step(946, action(keys, "save"))[0]

    remove = f"admin_sync:remove:{sid}"
    assert "Удалить сервер" in step(947, f"admin_server:{sid}")[1][remove]
    step(964, f"admin_field:capacity:{sid}")
    assert "целое число" in step(965, "bad", True)[0]
    assert "сохранены" in step(966, "9", True)[0]
    step(967, f"admin_field:srvname:{sid}")
    assert "сохранены" in step(968,"QA & Edited",True)[0]
    fixture.panel_ready=False
    assert "Не удалось связаться" in step(969, f"admin_cfg:check:{sid}")[0]
    assert "Не удалось обновить" in step(970, f"admin_inbounds:{sid}")[0]
    fixture.panel_ready=True
    _, drop = confirm_for(remove, "admin_sync:drop:")
    step(948, f"admin_server:{sid}")
    assert "устарело" in step(949, drop)[0]
    _, drop = confirm_for(remove, "admin_sync:drop:")
    with sqlite3.connect(dbfile) as db:
        uid = db.execute("SELECT id FROM users WHERE telegram_id=1").fetchone()[0]
        db.execute("INSERT INTO server_capacity_reservations(server_id,user_id,token) VALUES(?,?,'hold')",(sid,uid))
    assert "незавершённые" in step(950, drop)[0]
    with sqlite3.connect(dbfile) as db:
        db.execute("DELETE FROM server_capacity_reservations WHERE token='hold'")
        db.execute("UPDATE servers SET web_base_path='token' WHERE id=?",(sid,))
        tid = db.execute("INSERT INTO tariffs(name,duration_days) VALUES('Trial & QA',7)").lastrowid
        kid = db.execute("INSERT INTO vpn_keys(user_id,server_id,panel_email,sub_id,tariff_id) VALUES(?,?,'client1','other-sub',?)",(uid,sid,tid)).lastrowid
    with sqlite3.connect(dbfile) as db:
        db.execute("UPDATE vpn_keys SET first_use_duration_ms=3600000,panel_term_expiry_ms=-3600000,panel_term_enabled=1,panel_term_checked_at=unixepoch() WHERE id=?", (kid,))
    assert f"replace:{kid}" in step(971,f"key:{kid}")[1]
    assert "нет доступных подключений" in step(972,f"recreate:{kid}:999999")[0]
    assert "ключей — 1" in step(951,remove)[0]
    assert "сохранено" in edit_panel("/token/")
    assert "не совпадают" in edit_panel("/token/new/")
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT web_base_path FROM servers WHERE id=?",(sid,)).fetchone()==("/token/",)
        db.execute("UPDATE vpn_keys SET sub_id='expected-sub' WHERE id=?",(kid,))
    assert "сохранено" in edit_panel("/token/new/")
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT web_base_path,selected_inbound_ids FROM servers WHERE id=?",(sid,)).fetchone()==("/token/new/","[7]")
    step(952,f"admin_settrial:{tid}")
    ask = f"admin_confirmdel:{tid}"
    assert ask in step(953,f"admin_tariff:{tid}")[1]
    title, delete = confirm_for(ask,"admin_deletetariff:")
    assert "Пробная выдача" in title and "Trial &amp; QA" in title
    assert "устарело" in step(954,delete.replace(f":{tid}:",":1:"))[0]
    _, delete = confirm_for(ask,"admin_deletetariff:")
    assert "удалён" in step(955,delete)[0]
    assert "устарело" in step(956,delete)[0]
    assert f"admin_tariff:{tid}" not in step(957,"admin_tariffs")[1]
    assert "Отключена" in step(958,"admin_trials")[0]
    step(959,f"admin_toggle_tariff:{tid}")
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT is_deleted,is_active,is_visible FROM tariffs WHERE id=?",(tid,)).fetchone()==(1,0,0)
        assert db.execute("SELECT tariff_id,is_enabled FROM trial_offers WHERE is_primary=1").fetchone()==(None,0)
        assert db.execute("SELECT server_id,tariff_id FROM vpn_keys WHERE id=?",(kid,)).fetchone()==(sid,tid)
        dest = db.execute("SELECT id FROM servers WHERE name='QA Login'").fetchone()[0]
        db.execute("UPDATE servers SET selected_inbound_ids='[7]' WHERE id=?",(dest,))
        db.execute("INSERT OR IGNORE INTO server_groups(server_id,group_id) VALUES(?,1)",(dest,))
    fixture.old_sub="expected-sub"
    assert f"confirm:{kid}:{dest}" in step(973,f"replace:{kid}")[1]
    assert f"recreate:{kid}:{dest}" in step(974,f"confirm:{kid}:{dest}")[1]
    title, buttons = screen(975,1,f"recreate:{kid}:{dest}")
    assert fixture.old_removed and fixture.new_record, title
    new_client = fixture.new_record["client"]
    assert new_client["expiryTime"] == -3600000 and new_client["password"] and new_client["auth"]
    assert any(b.get("url","").endswith("/"+new_client["subId"]) for b in buttons.values()), title
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT server_id,sub_id FROM vpn_keys WHERE id=?",(kid,)).fetchone()==(dest,new_client["subId"])
        other = db.execute("INSERT INTO tariffs(name,duration_days) VALUES('Previously used',3)").lastrowid
        db.execute("UPDATE trial_offers SET tariff_id=?,is_enabled=0 WHERE is_primary=1",(other,))
        db.execute("INSERT INTO trial_offers(tariff_id,is_enabled) VALUES(?,0)",(other,))
    _, delete = confirm_for(f"admin_confirmdel:{other}","admin_deletetariff:")
    assert "удалён" in step(960,delete)[0]
    _, drop = confirm_for(remove,"admin_sync:drop:")
    assert "удалён из бота" in step(961,drop)[0]
    assert "устарело" in step(962,drop)[0]
    assert f"admin_server:{sid}" not in step(963,"admin_servers")[1]
    with sqlite3.connect(dbfile) as db:
        assert not db.execute("SELECT 1 FROM server_groups WHERE server_id=?",(sid,)).fetchone()
        assert not db.execute("SELECT 1 FROM servers WHERE id=?",(sid,)).fetchone()
        assert not db.execute("PRAGMA foreign_key_check").fetchall()
    # Offline panel. A normal removal must fail, then explicit local detachment must work.
    fixture.panel_ready=False
    ask = f"admin_sync:remove:{dest}"
    title, drop = confirm_for(ask,"admin_sync:drop:")
    assert "автоматически отвяжет" in title
    with sqlite3.connect(dbfile) as db:
        user_count = db.execute("SELECT count(*) FROM users").fetchone()[0]
        other_uid=db.execute("INSERT INTO users(telegram_id,referral_code) VALUES(907777,'extra1')").lastrowid
        duplicate_uid=db.execute("INSERT INTO users(telegram_id,referral_code) VALUES(908888,'extra2')").lastrowid
        web_uid=db.execute("INSERT INTO users(referral_code) VALUES('web-only')").lastrowid
        stale_key=db.execute("INSERT INTO vpn_keys(user_id,server_id,panel_email,sub_id,tariff_id,custom_name) VALUES(?,?,'retired','retired-sub',1,'Old server')",(duplicate_uid,dest)).lastrowid
        web_key=db.execute("INSERT INTO vpn_keys(user_id,server_id,panel_email,sub_id,tariff_id,traffic_used) VALUES(?,?,'site_old','web-sub',1,70)",(web_uid,dest)).lastrowid
    assert "устарело" in step(977,drop)[0]
    _,drop=confirm_for(ask,"admin_sync:drop:")
    refusal, alternatives = step(978,drop)
    assert "не удалён" in refusal and f"admin_sync:force_confirm:{dest}" in alternatives, refusal
    title, force = confirm_for(f"admin_sync:force_confirm:{dest}", "admin_sync:force:")
    assert "без запросов" in title and "Отвязано ключей — 3" in step(976,force)[0]
    with sqlite3.connect(dbfile) as db:
        assert not db.execute("SELECT 1 FROM servers WHERE id=?",(dest,)).fetchone()
        assert db.execute("SELECT server_id,panel_email,sub_id,tariff_id FROM vpn_keys WHERE id=?",(kid,)).fetchone()==(None,None,None,tid)
        assert db.execute("SELECT count(*) FROM rust_detached_keys WHERE key_id IN (?,?)",(kid,web_key)).fetchone()==(2,)
    fixture.panel_ready=True
    def remote(email,sub,tg):
        return {"email":email,"subId":sub,"tgId":tg,"enable":True,"expiryTime":-3600000,
                "limitHwid":3,"totalGB":1000,"traffic":{"up":10,"down":12},"inboundIds":[7]}
    fixture.imports=[remote("user_new","changed-sub","1"),remote("new","fresh",907777),
                     remote("site_old","web-sub",0),remote("foreign","other",909999),
                     remote("dup1","dup-a",908888),remote("dup2","dup-b",908888)]
    step(979,"admin_addserver")
    _,groups=step(980,"admin_addsrv:token")
    step(981,action(groups,"group"))
    step(982,"Replacement",True)
    step(983,host+"/token",True)
    _,kb=step(984,"local-api-key",True)
    title,kb=step(985,action(kb,"save"))
    assert "Восстановлено привязок — 2" in title and "Добавлено ключей — 1" in title and "Пропущено — 3" in title,title
    replacement=int(next(k for k in kb if k.startswith("admin_save:")).split(":")[1])
    step(987,f"admin_select:{replacement}:7")
    assert "остались без изменений" in step(988,f"admin_save:{replacement}")[0]
    assert "Уже привязано — 3" in step(986,f"admin_sync:reload:{replacement}")[0]
    # The ordinary account can discard the unmatched key after the server change.
    _,actions=screen(989,908888,"cmd_my_keys")
    assert f"delete:{stale_key}" in actions and f"configure:{stale_key}" in actions,actions
    prompt,actions=screen(990,908888,f"delete:{stale_key}")
    assert "Old server" in prompt
    screen(991,908888,next(k for k in actions if k.startswith("delete_ok:")))
    print("Ordinary user deleted a detached key after server replacement")
    with sqlite3.connect(dbfile) as db:
        assert db.execute("SELECT id,server_id,tariff_id,sub_id FROM vpn_keys WHERE id=?",(kid,)).fetchone()==(kid,replacement,tid,"changed-sub")
        assert db.execute("SELECT sub_id,traffic_used FROM vpn_keys WHERE id=?",(web_key,)).fetchone()==("web-sub",70)
        assert db.execute("SELECT sub_id,max_ips_override,traffic_used,traffic_limit,first_use_duration_ms FROM vpn_keys WHERE user_id=?",(other_uid,)).fetchall()==[("fresh",3,22,1000,3600000)]
        assert not db.execute("SELECT 1 FROM vpn_keys WHERE user_id=?",(duplicate_uid,)).fetchone()
        assert db.execute("SELECT count(*) FROM users").fetchone()==(user_count+3,)
        assert not db.execute("SELECT 1 FROM users WHERE telegram_id=909999").fetchone()
        assert not db.execute("SELECT 1 FROM rust_detached_keys WHERE key_id IN (?,?)",(kid,web_key)).fetchone()
        assert not db.execute("PRAGMA foreign_key_check").fetchall()
    print("Offline server deletion and automatic key import for known accounts only passed")
    print("Server removal after key transfer, protected bindings, panel address change, active and disabled trial deletion passed")
    print("Step-by-step server setup, validation, back, retry, authentication, groups and inbound selection passed")


def mail_test(work):
    dbfile = Path(work, "data/vpn_bot.db")
    with sqlite3.connect(dbfile) as db:
        db.execute("UPDATE users SET is_bot_blocked=1 WHERE telegram_id!=1")
    def callback(data, prefix):
        return next(x["callback_data"] for row in data["reply_markup"]["inline_keyboard"]
                    for x in row if x.get("callback_data","").startswith(prefix))

    def submit(i, mode):
        screen(i, 1, "admin_compose:0")
        incoming.put({"update_id":i+1, "message":{"message_id":i+1, "from":{"id":1},
           "chat":{"id":1,"type":"private"}, "poll":{"type":"regular","question":"QA",
           "total_voter_count":3,"is_closed":False,"is_anonymous":True,"allows_multiple_answers":False}}})
        pick=callback(outgoing.get(timeout=10)[1], "admin_mail_poll:"+mode+":")
        update(i+2,1,pick)
        expected="copyMessage" if mode=="clean" else "forwardMessage"
        assert outgoing.get(timeout=10)[0]==expected
        update(i+3,1,callback(outgoing.get(timeout=10)[1],"admin_send:"))
        batch=[outgoing.get(timeout=10) for _ in range(4)]
        assert [m for m,data in batch if m in {"copyMessage","forwardMessage"}]==[expected,"forwardMessage"]
        report=next(data for m,data in batch if "Доставлено 1" in data.get("text",""))
        time.sleep(.1)
        if mode=="clean":
            update(i+4,1,callback(report,"admin_mail_close:"))
            method,args=outgoing.get(timeout=10)
            assert method=="stopPoll" and args=={"chat_id":1,"message_id":8}
            assert "закрыто" in outgoing.get(timeout=10)[1]["text"]
        else:
            assert "автор" in report["text"] and "admin_mail_close" not in str(report)
        return callback(next(d for m,d in batch if "запущена" in d.get("text","")), "admin_mail_stop:")
    stale=submit(600, "clean")
    submit(610, "preserve")
    with sqlite3.connect(dbfile) as db:
        db.executemany("INSERT INTO users(telegram_id,referral_code,last_activity_at) VALUES(?,?,unixepoch())",
                       [(99000+i, "campaign"+str(i)) for i in range(42)])
        db.execute("UPDATE settings SET value=? WHERE key='broadcast_message'",
                   [json.dumps({"text":"Saved %user_name% / %telegram_id%","photo_file_id":"qa-image"})])
    update(620,1,"admin_mail_saved:0")
    meth,data=outgoing.get(timeout=10)
    assert meth=="sendPhoto" and data["caption"]=="Saved &lt;test&gt; / 1" and data["photo"]=="qa-image", (meth,data)
    update(621,1,callback(outgoing.get(timeout=10)[1],"admin_send:"))
    first=outgoing.get(timeout=10)
    while first[0]=="sendPhoto":
        first=outgoing.get(timeout=10)
    stop=callback(first[1],"admin_mail_stop:")
    assert stop!=stale
    update(622,1,stale)
    # A stale stop request must have no effect on a newer broadcast.
    seen=0
    while seen<3:
        meth,data=outgoing.get(timeout=10)
        if meth=="sendPhoto":
            seen+=1
        else:
            assert "остановлена" not in data.get("text","")
    update(623,1,stop)
    replies=[]
    for _ in range(48):
        meth,data=outgoing.get(timeout=10)
        if meth!="sendPhoto":
            replies.append(data.get("text",""))
        if any("Рассылка остановлена" in t for t in replies) and any("Остановка запрошена" in t for t in replies):
            break
    assert any("Рассылка остановлена" in t and "Доставлено 43" not in t for t in replies), replies
    print("Clean/shared polls, preserved votes, close, legacy photo, substitution, stale stop and cancellation passed")


def run(executable, fixture):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    with tempfile.TemporaryDirectory() as work:
        cfg = {"language": "ru", "admin_ids": [1], "bot_token": "123456:" + secrets.token_urlsafe(),
               "telegram_api": ["http://127.0.0.1:" + str(fixture.server_port)],
               "telegram_oauth": ["https://oauth.telegram.org"], "web_port": port,
               "database": "data/vpn_bot.db"}
        Path(work, "rust-config.json").write_text(json.dumps(cfg))
        process = subprocess.Popen([str(Path(executable).resolve())], cwd=work)
        try:
            for _ in range(100):
                assert process.poll() is None
                try:
                    with urlopen(f"http://127.0.0.1:{port}/health") as r:
                        assert json.load(r)["ready"]
                        break
                except OSError:
                    time.sleep(.1)
            _, main = screen(1, 2, "/start")
            assert main["cmd_my_keys"]["text"] == "🔑 Подписка"
            assert main["cmd_my_keys"]["style"] == "primary"
            assert main["cmd_buy"]["style"] == "primary"
            assert "admin_panel" not in main
            update(2, 2, "admin_panel")
            update(3, 1, "/admin")
            dashboard = outgoing.get(timeout=10)[1]["reply_markup"]["inline_keyboard"]
            assert [[b["callback_data"] for b in row] for row in dashboard] == [
                ["admin_servers", "admin_payments"], ["admin_users", "admin_marketing"],
                ["admin_bot_settings", "admin_modules"], ["cmd_back_main"]]
            assert "admin_panel" in screen(746, 1, "admin_modules")[1]
            _, marketing = screen(747, 1, "admin_marketing")
            assert list(marketing) == ["admin_broadcast", "admin_refs", "admin_codes:promo",
                                       "admin_codes:coupon", "admin_panel", "cmd_back_main"]
            _, settings = screen(4, 1, "admin_bot_settings")
            assert "admin_email:config" not in settings and len(settings) <= 11
            assert "admin_telegram" not in settings
            assert "admin_cfg:open:22" not in screen(748, 1, "admin_payments")[1]
            assert "admin_ref_options" in screen(749, 1, "admin_refs")[1]
            assert "admin_coupons_auto" in screen(750, 1, "admin_codes:coupon")[1]
            fields, switches = set(), set()
            for i, section in enumerate(["admin_web","admin_limits","admin_notifications","admin_telegram",
                                         "admin_cleanup:open","admin_ref_options","admin_coupons_auto","admin_addons"]):
                if i < 3 or i == 4:
                    assert section in settings
                _, actions = screen(751+i, 1, section)
                assert len(actions) <= 10
                for target, button in actions.items():
                    assert "_enabled" not in button["text"]
                    if target.startswith("admin_cfg:open:"):
                        fields.add(int(target.split(":")[-1]))
                    if target.startswith("admin_flag:"):
                        switches.add(int(target.split(":")[-1]))
            assert fields == set(range(33)) - {22}, fields
            assert switches == {3, 4, 18}, switches
            assert "admin_web" in screen(758, 1, "admin_cfg:open:19")[1]
            assert "admin_cleanup:open" in screen(759, 1, "admin_cfg:open:5")[1]
            appearance = screen(762, 1, "admin_appearance")[1]
            assert "admin_pages" not in appearance and "Редактор страниц" not in str(appearance)
            assert "admin_edit_texts" in settings
            assert list(appearance)==["admin_text:"+k for k in ("main","help","prepayment","key_delivery","news","support")]+["admin_bot_settings"]
            assert "admin_cfg:open:10" in screen(1150,1,"admin_telegram")[1]
            assert "Обычная" in settings["admin_sub_format"]["text"]
            assert "✅" in screen(740, 1, "admin_sub_format")[1]["admin_sub_format:standard"]["text"]
            for i in [741, 742]:
                assert "✅" in screen(i, 1, "admin_sub_format:json")[1]["admin_sub_format:json"]["text"]
            update(743, 2, "admin_sub_format:standard")
            assert "JSON" in screen(744, 1, "admin_bot_settings")[1]["admin_sub_format"]["text"]
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                assert db.execute("SELECT value FROM settings WHERE key='subscription_format'").fetchone() == ("json",)
            assert "✅" in screen(745, 1, "admin_sub_format:standard")[1]["admin_sub_format:standard"]["text"]
            assert "cmd_back_main" in screen(5, 2, "cmd_my_keys")[1]
            print("Telegram getMe, polling, /start, keyboard colors and admin isolation passed")
            assert "admin_limits" in screen(260,1,"admin_cfg:list")[1]
            screen(261,1,"admin_cfg:open:10")
            def message(i,uid,text):
                incoming.put({"update_id":i,"message":{"message_id":i,"from":{"id":uid},"chat":{"id":uid,"type":"private"},"text":text}})
                return outgoing.get(timeout=10)[1]
            assert "✅" in message(262,1,json.dumps({"message_text":"Menu","rows":[[{"label":"Keys","command":"/my_keys"}]]}))["text"]
            update(263,2,"/start")
            assert outgoing.get(timeout=10)[1]["reply_markup"]["keyboard"][0][0]["text"]=="Keys"
            assert outgoing.get(timeout=10)[1]["reply_markup"]["inline_keyboard"]
            assert message(264,2,"Keys")["text"]==screen(265,2,"/mykeys")[0]
            screen(266,1,"admin_cfg:open:10")
            assert "✅" in message(267,1,"-")["text"]
            print("Persistent reply keyboard, aliases and live removal passed")
            screen(271,2,"/support")
            incoming.put({"update_id":272,"message":{"message_id":272,"chat":{"id":2,"type":"private"},"from":{"id":2},"text":"Help"}})
            assert outgoing.get(timeout=10)[0]=="copyMessage"
            assert outgoing.get(timeout=10)[1]["reply_markup"]["inline_keyboard"][0][0]["callback_data"]=="admin_reply:1"
            assert outgoing.get(timeout=10)[1]["chat_id"]==2
            assert "admin_ticket:view:1:0" in screen(273,1,"admin_ticket:list")[1]
            screen(274,1,"admin_reply:1")
            copy=message(275,1,"Answer")
            assert copy["chat_id"]==2 and copy["reply_markup"]["inline_keyboard"][0][0]["callback_data"]=="support_reply:1"
            assert "✅" in outgoing.get(timeout=10)[1]["text"]
            assert "Answer" in screen(276,1,"admin_ticket:view:1:0")[0]
            screen(277,1,"admin_ticket:close:1")
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                assert db.execute("SELECT status,assigned_admin_id FROM support_threads").fetchone()==("closed",1)
                assert db.execute("SELECT count(*) FROM support_messages").fetchone()==(2,)
            print("Support ticket, exclusive assignment, reply, history and closure passed")
            _, users = screen(200, 1, "admin_users")
            assert {"admin_users:0:0", "admin_ticket:list", "admin_find", "admin_adduser"} <= users.keys()
            assert not any(key.startswith("admin_user:") for key in users)
            assert "admin_filters:0" in screen(765, 1, "admin_users:0:0")[1]
            assert "admin_filters:256" in screen(201, 1, "admin_filters:0")[1]
            assert "admin_users:0:64" in screen(202, 1, "admin_filters:64")[1]
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.executemany("INSERT INTO users(telegram_id) VALUES(?)", [(9000+i,) for i in range(8)])
                db.executemany("INSERT INTO tariff_groups(name) VALUES(?)", [(f"Page {i}",) for i in range(8)])
            first_page = screen(767, 1, "admin_users:0:64")[1]
            assert "admin_users:8:64" in first_page
            second_page = screen(768, 1, "admin_users:8:64")[1]
            assert "admin_users:0:64" in second_page
            card = next(k for k in second_page if k.startswith("admin_user:"))
            assert "admin_users:8:64" in screen(769, 1, card)[1]
            assert "admin_groups:1" in screen(770, 1, "admin_groups")[1]
            assert "admin_groups:0" in screen(771, 1, "admin_groups:1")[1]
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.execute("DELETE FROM users WHERE telegram_id BETWEEN 9000 AND 9007")
                db.execute("DELETE FROM tariff_groups WHERE name LIKE 'Page %'")
            print("Admin navigation, settings coverage and filtered page return passed")
            assert "admin_audience:2" in screen(203, 1, "admin_broadcast")[1]
            assert "admin_compose:3" not in screen(204, 1, "admin_audience:3")[1]
            assert "admin_compose:2" in screen(205, 1, "admin_audience:2")[1]
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.execute("UPDATE users SET is_bot_blocked=1 WHERE telegram_id=2")
            screen(206, 1, "admin_compose:2")
            incoming.put({"update_id":207,"message":{"message_id":207, "from":{"id":1},
                          "chat":{"id":1,"type":"private"}, "text":"local preview only"}})
            method, preview = outgoing.get(timeout=10)
            assert method == "copyMessage" and preview["chat_id"] == 1
            confirmation = outgoing.get(timeout=10)[1]
            assert "Получателей 1" in confirmation["text"]
            button = confirmation["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
            assert button.startswith("admin_send:")
            update(208, 1, button)
            sent = [outgoing.get(timeout=10) for _ in range(3)]
            assert [data["chat_id"] for method,data in sent if method=="copyMessage"] == [1]
            assert any("Доставлено 1" in data.get("text","") for _,data in sent)
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.execute("UPDATE users SET is_bot_blocked=0 WHERE telegram_id=2")
            print("Directory filters, broadcast preview, confirmation and blocked recipient exclusion passed")
            # Old Telegram messages can still send callbacks after an upgrade.
            for i, stale in enumerate(["admin_pages", "admin_page:main", "admin_ed:new", "admin_ed:create"]):
                text, actions = screen(209+i,1,stale)
                assert not any(key.startswith(("admin_page", "admin_ed:")) for key in actions)
                assert "недоступно" in text.lower(), text
            assert screen(217,2,"/start")[1]["cmd_my_keys"] == main["cmd_my_keys"]
            print("Retired editor actions rejected and user menu preserved")
            # Only six fixed choices. Telegram input retains message formatting and media.
            _,items=screen(1151,1,"admin_edit_texts")
            assert items==appearance
            for i,key in enumerate(["main","help","prepayment","key_delivery"]):
                name="admin_text:"+key
                assert name+":help" in screen(1152+i*2,1,name)[1]
                assert "%user_name%" in screen(1153+i*2,1,name+":help")[0]
            screen(1160,1,"admin_text:main")
            def posted(i,**content):
                incoming.put({"update_id":i,"message":{"message_id":i,"from":{"id":1},"chat":{"id":1,"type":"private"},**content}})
                return outgoing.get(timeout=10)
            preview=posted(1161,text="🌐 Hi %telegram_id% <test>",entities=[{"type":"bold","offset":3,"length":2}])[1]
            assert "<b>Hi</b>" in preview["text"] and "&lt;test&gt;" in preview["text"],preview
            assert "<b>Hi</b> 2 " in screen(1162,2,"/start")[0]
            method,preview=posted(1163,photo=[{"file_id":"small"},{"file_id":"large"}])
            assert method=="sendPhoto" and preview["photo"]=="large" and "<b>Hi</b>" in preview["caption"]
            method,preview=posted(1164,text="Hello %user_name%")
            assert method=="sendPhoto" and preview["photo"]=="large"
            assert "Hello " in screen(1165,1,"admin_text:main:remove")[0]
            assert "Hello " in screen(1166,2,"/start")[0]
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.execute("UPDATE pages SET text_custom='QR https://old.test', image_custom='old' WHERE page_key='key_delivery'")
            assert screen(1167,1,"admin_text:key_delivery")[0] == "🔑 Подписка"
            assert "только текст" in posted(1168,video={"file_id":"demo"})[1]["text"]
            title, buttons = screen(1869,2,"page:key_delivery")
            assert title == "🔑 Подписка" and list(buttons) == ["cmd_help","cmd_my_keys","cmd_back_main"]
            screen(1169,1,"admin_text:news:url")
            assert "Проверьте" in message(1170,1,"javascript:void(0)")["text"]
            assert "https://example.org/news" in message(1171,1,"https://example.org/news")["text"]
            screen(1172,1,"admin_text:news:name")
            message(1173,1,"Updates")
            def help_links(i):
                update(i,2,"/help")
                body=outgoing.get(timeout=10)[1]
                return {b["text"]:b["url"] for row in body["reply_markup"]["inline_keyboard"] for b in row if "url" in b}
            assert help_links(1174)["📢 Updates"]=="https://example.org/news"
            screen(1175,1,"admin_text:news:hide")
            assert "📢 Updates" not in help_links(1176)
            screen(1177,1,"admin_text:news:show")
            screen(1178,1,"admin_text:support:url")
            message(1179,1,"https://example.org/support")
            links=help_links(1180)
            assert "https://example.org/support" in links.values() and "📢 Updates" in links
            assert "недоступно" in screen(1181,1,"admin_text:balance_topup_amount")[0].lower()
            print("Fixed texts, formatting, attachments and Help link controls passed")

            with sqlite3.connect(Path(work, "data/vpn_bot.db")) as db:
                db.execute("INSERT INTO tariffs(name,duration_days,group_id,price_minor,max_ips) VALUES('QA',3,1,100,2)")
            text, buttons = screen(800,1,"admin_trials")
            assert "🔴 Отключена" in text and "admin_trialoff" not in buttons
            assert "admin_settrial:2" in buttons
            text, buttons = screen(801,1,"admin_settrial:2")
            assert "🟢 Включена" in text and "QA" in text
            assert buttons["admin_settrial:2"]["text"].startswith("✅")
            assert "каждой группе" in screen(802,1,"admin_scope")[1]["admin_scope"]["text"]
            assert "на аккаунт" in screen(803,1,"admin_scope")[1]["admin_scope"]["text"]
            text, buttons = screen(804,1,"admin_trialoff")
            assert "🔴 Отключена" in text and not buttons["admin_settrial:2"]["text"].startswith("✅")
            assert "cmd_trial" not in screen(1800,2,"/start")[1]
            assert "activate:1" not in screen(1801,2,"cmd_trial")[1]
            screen(1802,1,"admin_settrial:2")
            assert "🟢 Включена" in screen(1803,1,"admin_trials")[0]
            home = screen(1804,2,"/start")[1]
            assert "cmd_trial" in home, home
            assert home["cmd_trial"]["style"] == "success"
            assert "activate:1" in screen(1805,2,home["cmd_trial"]["callback_data"])[1]
            assert "cmd_trial" in screen(1806,2,"cmd_back_main")[1]
            screen(1807,1,"admin_trialoff")
            assert "cmd_trial" not in screen(1808,2,"cmd_back_main")[1]
            screen(1809,1,"admin_settrial:2")
            with sqlite3.connect(Path(work, "data/vpn_bot.db")) as db:
                used = db.execute("INSERT INTO trial_activations(user_id,offer_id,tariff_id,group_id) SELECT id,1,2,1 FROM users WHERE telegram_id=2").lastrowid
            assert "cmd_trial" not in screen(1810,2,"/start")[1]
            with sqlite3.connect(Path(work, "data/vpn_bot.db")) as db:
                db.execute("DELETE FROM trial_activations WHERE id=?", (used,))
            print("Trial selection, scope, disable, re-enable and activation button passed")
            if "QA_XUI_TOKEN_FILE" in os.environ:
                with sqlite3.connect(Path(work, "data/vpn_bot.db")) as db:
                    auth = Path(os.environ["QA_XUI_TOKEN_FILE"]).read_text().split(":", 1)[1].strip()
                    db.execute("""INSERT INTO servers(name,host,port,web_base_path,login,password,protocol,api_token,panel_version,selected_inbound_ids)
                       VALUES('Local','127.0.0.1',19245,'/qa/','','','http',?,'3.12.0','[]')""",(auth,))
                    db.execute("INSERT INTO server_groups VALUES(1,1)")
                assert "admin_field:capacity:1" in screen(225,1,"admin_server:1")[1]
                assert "admin_field:devices:2" in screen(226,1,"admin_tariff:2")[1]
                for i, action, content in [(227,"capacity:1","11"),(229,"devices:2","3")]:
                    screen(i,1,"admin_field:"+action)
                    incoming.put({"update_id":i+1, "message":{"message_id":i+1,"from":{"id":1},
                                  "chat":{"id":1,"type":"private"},"text":content}})
                    view = outgoing.get(timeout=10)[1]
                    assert "сохранены" in view["text"] and auth not in str(view)
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    assert db.execute("SELECT max_users FROM servers WHERE id=1").fetchone()==(11,)
                    assert db.execute("SELECT max_ips FROM tariffs WHERE id=2").fetchone()==(3,)
                print("Editing capacity and devices passed")
                assert "admin_cfg:sync:1" in screen(268,1,"admin_cfg:check:1")[1]
                assert "✅" in screen(269,1,"admin_cfg:set:0:hwid")[0]
                _, ids = screen(6,1,"admin_inbounds:1")
                assert "⬜" in ids["admin_select:1:1"]["text"]
                _, selected = screen(7,1,"admin_select:1:1")
                assert "☑" in selected["admin_select:1:1"]["text"]
                screen(8,1,"admin_save:1")
                assert "activate:1" in screen(9,2,"cmd_trial")[1]
                title, trial_buttons = screen(10,2,"activate:1")
                assert title == "🔑 Подписка"
                assert list(trial_buttons)[1:] == ["cmd_help","cmd_my_keys","cmd_back_main"]
                assert next(iter(trial_buttons.values()))["url"]
                assert "renew:1" in screen(11,2,"cmd_my_keys")[1]
                assert "replace:1" in screen(12,2,"key:1")[1]
                assert "confirm:1:1" in screen(13,2,"replace:1")[1]
                assert "recreate:1:1" in screen(14,2,"confirm:1:1")[1]
                text, buttons = screen(15,2,"recreate:1:1")
                assert text == "🔑 Подписка" and list(buttons) == list(trial_buttons)
                assert any(x.get("url") and x.get("style")=="success" for x in buttons.values())
                print("Admin inbound selection, trial and replacement without QR passed")
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    db.execute("UPDATE settings SET value='1' WHERE key='stars_enabled'")
                    db.execute("UPDATE tariffs SET traffic_limit_gb=2 WHERE id=2")
                assert "tariff:1:2" in screen(16, 2, "renew:1")[1]
                assert "pay:1:2:stars" in screen(17, 2, "tariff:1:2")[1]
                update(18, 2, "pay:1:2:stars")
                method, invoice = outgoing.get(timeout=10)
                assert method == "sendInvoice" and invoice["currency"] == "XTR", method
                price = invoice["prices"][0]["amount"]
                assert not invoice.get("need_email") and not invoice.get("send_email_to_provider")
                receipt = {"invoice_payload": invoice["payload"], "currency": "XTR", "total_amount": price}
                for i, amount in [(19, price+1), (20,price)]:
                    incoming.put({"update_id": i, "pre_checkout_query": dict(receipt, **{
                        "from": {"id": 2}, "id": str(i), "total_amount": amount})})
                    method, answer = outgoing.get(timeout=10)
                    assert method == "answerPreCheckoutQuery" and answer["ok"] == (amount==price)
                for i in [21,22]:
                    incoming.put({"update_id": i, "message": {
                        "message_id": i, "chat": {"id": 2, "type": "private"},
                        "from": {"id": 2, "username": "qa_user"}, "successful_payment": dict(
                            receipt, telegram_payment_charge_id="local-stars-receipt")}})
                    method, paid = outgoing.get(timeout=15)
                    assert method in ("sendMessage","editMessageText") and paid["text"] == "🔑 Подписка"
                    assert paid["reply_markup"]["inline_keyboard"][0][0]["url"]
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    assert db.execute("SELECT count(*) FROM vpn_keys").fetchone() == (1,)
                    assert db.execute("SELECT status FROM payments WHERE order_id=?", (invoice["payload"],)).fetchone() == ("paid",)
                    assert db.execute("SELECT provider_id,provider_payment_id,status FROM payment_provider_orders WHERE order_id=?", (invoice["payload"],)).fetchone() == ("stars","local-stars-receipt","succeeded")
                print("Stars invoice, invalid amount rejection and duplicate confirmation passed")
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    for key,value in [("referral_enabled","1"),("referral_reward_type","balance"),("cards_enabled","1"),("cards_provider_token","qa-token"),("cards_currency","RUB"),("coupon_auto_enabled","1")]:
                        db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)",(key,value))
                assert "RUB" in screen(251,2,"balance_topup")[0]
                incoming.put({"update_id":252,"message":{"message_id":252,"from":{"id":2},"chat":{"id":2,"type":"private"},"text":"120,10"}})
                method,response=outgoing.get(timeout=10)
                assert any(b.get("callback_data")=="fund:12010:cards" for row in response["reply_markup"]["inline_keyboard"] for b in row)
                update(253,2,"fund:12010:cards")
                method,invoice=outgoing.get(timeout=10)
                assert method=="sendInvoice" and invoice["prices"][0]["amount"]==12010
                assert invoice["provider_token"] == "qa-token"
                assert not any(key in invoice for key in ("provider_data", "need_email", "send_email_to_provider", "need_phone_number"))
                for i in [254,255]:
                    incoming.put({"update_id":i,"message":{"message_id":i,"chat":{"id":2,"type":"private"},"from":{"id":2},
                        "successful_payment":{"currency":"RUB","total_amount":12010,"invoice_payload":invoice["payload"],"telegram_payment_charge_id":"local-card"}}})
                    notice=outgoing.get(timeout=10)[1]["text"]
                    assert "120.10" in notice
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    assert db.execute("SELECT personal_balance FROM users WHERE telegram_id=2").fetchone()==(12010,)
                    coupons=db.execute("SELECT code FROM promo_codes WHERE source=?",("auto_payment:"+invoice["payload"],)).fetchall()
                    assert len(coupons)==1 and coupons[0][0] in notice
                    db.execute("INSERT INTO promo_codes(type,code,discount_percent) VALUES('promo','LINKQA',15)")
                assert "LINKQA" in screen(256,2,"/start pr_LINKQA")[0]
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    assert db.execute("SELECT count(*) FROM promo_link_visits WHERE code='LINKQA'").fetchone()==(1,)
                print("Telegram top-up, generic card invoice and exactly one credit passed")
            assert "admin_providers" in screen(146,1,"admin_payments")[1]
            providers = screen(147,1,"admin_providers")[1]
            assert "admin_provider:stripe" in providers and "admin_provider:platega" in providers
            assert "admin_provider:yookassa_qr" not in providers
            assert "admin_provider_edit:stripe:0" in screen(148,1,"admin_provider:stripe")[1]
            screen(149,1,"admin_provider_toggle:stripe")
            with sqlite3.connect(Path(work, "data/vpn_bot.db")) as db:
                assert db.execute("SELECT value FROM settings WHERE key='stripe_enabled'").fetchone() == ("0",)
            assert "admin_refs_mode" in screen(150,1,"admin_refs")[1]
            update(151,1,"admin_backup")
            assert outgoing.get(timeout=30)[0] == "sendDocument"
            assert "отправлена" in outgoing.get(timeout=10)[1]["text"]
            archives = list(Path(work,"data/backups").glob("backup_*.zip"))
            assert len(archives) == 1
            with zipfile.ZipFile(archives[0]) as archive:
                names = archive.namelist()
                assert "vpn_bot.db" in names and "rust-config.json" not in names
                if "QA_XUI_TOKEN_FILE" in os.environ:
                    assert any(x.endswith("_x-ui.db") for x in names), names
                restored = Path(work, "restored.db")
                restored.write_bytes(archive.read("vpn_bot.db"))
            with sqlite3.connect(restored) as saved:
                assert saved.execute("PRAGMA integrity_check").fetchone() == ("ok",)
                assert saved.execute("SELECT count(*) FROM users").fetchone() == (2,)
            print("Backup snapshot extraction and SQLite integrity passed")
            with sqlite3.connect(Path(work, "data/vpn_bot.db")) as db:
                accounts = dict(db.execute("SELECT telegram_id,id FROM users"))
            target = accounts[2]
            protected = accounts[1]
            assert f"admin_remove:{protected}" not in screen(152,1,f"admin_user:{protected}")[1]
            assert "admin_group:1" in screen(220,1,"admin_groups")[1]
            assert "admin_monthly:1:1" in screen(766,1,"admin_group:1")[1]
            assert "admin_monthly:1:0" in screen(221,1,"admin_monthly:1:1")[1]
            if "QA_XUI_TOKEN_FILE" in os.environ:
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    clients = db.execute("SELECT panel_email,sub_id FROM vpn_keys WHERE user_id=?", (target,)).fetchall()
                for i, banned in [(222,1),(223,1),(224,0)]:
                    result, actions = screen(i,1,f"admin_ban:{target}:{banned}")
                    assert f"admin_ban:{target}:{1-banned}" in actions and "⚠️" not in result, result
                    for email, sub in clients:
                        with urlopen(Request("http://127.0.0.1:19245/qa/panel/api/clients/get/"+email,
                                             headers={"Authorization":"Bearer "+auth})) as response:
                            obj = json.load(response)["obj"]
                            client = obj.get("client",obj)
                            assert client["subId"] == sub and client["enable"] == (not banned)
                print("Ban, replay and unban verified on all linked panel clients")
                process.terminate()
                process.wait(timeout=15)
                time.sleep(.35)  # Drain the prior long poll before starting a new consumer.
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    # The reset must honor the purchased quota even if the catalog changes.
                    db.execute("UPDATE tariffs SET traffic_limit_gb=3 WHERE id=2")
                    assert db.execute("SELECT json_extract(tariff_json,'$.traffic_limit_gb') FROM key_entitlements WHERE key_id=1").fetchone() == (2,)
                    db.execute("UPDATE vpn_keys SET traffic_used=100 WHERE id=1")
                    db.execute("UPDATE rust_key_sync SET month=strftime('%Y-%m','now'),reset_stage='pending' WHERE key_id=1")
                process = subprocess.Popen([str(Path(executable).resolve())],cwd=work)
                for _ in range(100):
                    with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                        status = db.execute("""SELECT k.traffic_used,k.traffic_limit,s.reset_stage
                            FROM vpn_keys k JOIN rust_key_sync s ON k.id=s.key_id WHERE k.id=1""").fetchone()
                    if status == (0,2147483648,""):
                        break
                    time.sleep(.1)
                assert status == (0,2147483648,""), status
                print("Pending group quota reset resumed after restart and new panel limit verified")
                def typed(i, content):
                    incoming.put({"update_id":i, "message":{"message_id":i,"from":{"id":1},"chat":{"id":1,"type":"private"},"text":content}})
                    return outgoing.get(timeout=12)[1]
                def confirm(i, view):
                    button = next(b["callback_data"] for row in view["reply_markup"]["inline_keyboard"] for b in row if b.get("callback_data","").startswith("admin_k:confirm:"))
                    assert "применены" in screen(i,1,button)[0]
                def select(i, op):
                    return screen(i,1,f"admin_k:{op}:{target}:1")
                assert f"admin_k:show:{target}:1" in select(240,"card")[1]
                select(241,"custom")
                typed(242,"8")
                typed(1242,"10")
                confirm(243,typed(1243,"4"))
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    email,sub = db.execute("SELECT panel_email,sub_id FROM vpn_keys WHERE id=1").fetchone()
                def panel_key():
                    with urlopen(Request("http://127.0.0.1:19245/qa/panel/api/clients/get/"+email,
                                         headers={"Authorization":"Bearer "+auth})) as response:
                        row=json.load(response).get("obj")
                        return (row.get("client",row) if row else None)
                p = panel_key()
                assert p["subId"]==sub and p["totalGB"]==8*1073741824 and p.get("limitIp",0)==0 and p.get("limitHwid",0)==4
                select(244,"extend")
                confirm(246,typed(245,"2"))
                assert panel_key()["expiryTime"]==p["expiryTime"]+2*86400000
                # Retire only a disposable QA client, and keep the original subscription for renewal.
                process.terminate()
                process.wait(timeout=15)
                time.sleep(.35)
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    db.execute("UPDATE vpn_keys SET expires_at=datetime('now','-2 days') WHERE id=1")
                    db.execute("UPDATE settings SET value='1' WHERE key='expired_key_panel_cleanup_delay_days'")
                old = panel_key()
                old.update(expiryTime=int(time.time()-172800)*1000, enable=False)
                if old.get("uuid"): old["id"]=old["uuid"]
                allowed = "id email security limitIp limitHwid tgId subId comment reset resetDay resetWeekday resetMax group password auth flow secret adTag reverse expiryTime totalGB enable".split()
                old = {k:v for k,v in old.items() if k in allowed}
                with urlopen(Request("http://127.0.0.1:19245/qa/panel/api/clients/update/"+email+"?inboundIds=1",
                          json.dumps(old).encode(), {"Authorization":"Bearer "+auth, "Content-Type":"application/json"})) as response:
                    result = json.load(response)
                    assert result["success"],result.get("msg")
                process = subprocess.Popen([str(Path(executable).resolve())],cwd=work)
                for _ in range(60):
                    if panel_key() is None: break
                    time.sleep(.1)
                assert panel_key() is None
                select(247,"extend")
                confirm(249,typed(248,"5"))
                assert panel_key()["subId"]==sub and panel_key()["enable"]
                print("Admin plan, devices, extension, panel retirement and reactivation with unchanged URL passed")
                assert "admin_sync:pull:1" in screen(300,1,"admin_sync:menu:1")[1]
                def change_db(delta):
                    with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                        db.execute("UPDATE vpn_keys SET expires_at=datetime(expires_at,?) WHERE id=1",(delta,))
                def preview(i,op):
                    txt,buttons=screen(i,1,f"admin_sync:{op}:1")
                    assert email in txt,txt
                    return next(key for key in buttons if key.startswith("admin_sync:apply:1:"))
                before=panel_key()["expiryTime"]
                change_db("+1 day")
                stale=preview(301,"push")
                assert panel_key()["expiryTime"]==before
                change_db("+1 day")
                screen(302,1,stale)
                assert panel_key()["expiryTime"]==before
                applied=screen(304,1,preview(303,"push"))[0]
                assert panel_key()["expiryTime"]==before+172800000,applied
                change_db("-1 day")
                applied=screen(306,1,preview(305,"pull"))[0]
                with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                    assert db.execute("SELECT unixepoch(expires_at)*1000 FROM vpn_keys WHERE id=1").fetchone()==(before+172800000,),applied
                assert "admin_sync:apply" not in str(screen(307,1,"admin_sync:missing:1")[1])
                print("Panel preview, stale data rejection and both directions of manual sync passed")
            prompt = screen(153,1,f"admin_remove:{target}")[1]
            assert any(x.startswith("admin_remove_ok:") for x in prompt)
            screen(154,1,f"admin_user:{target}")
            prompt = screen(155,1,f"admin_remove:{target}")[1]
            confirm = next(x for x in prompt if x.startswith("admin_remove_ok:"))
            result = screen(156,1,confirm)[0]
            assert "Аккаунт удалён" in result, result
            with sqlite3.connect(Path(work, "data/vpn_bot.db")) as db:
                assert db.execute("SELECT telegram_id FROM users").fetchall() == [(1,)]
                assert db.execute("PRAGMA foreign_key_check").fetchall() == []
            print("Admin protection, cancellation and confirmed account removal passed")
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.execute("UPDATE pages SET text_custom='custom QA' WHERE page_key='main'")
                before=db.execute("SELECT id,telegram_id FROM users").fetchall()
            def prompt_reset(i):
                verify=next(k for k in screen(i,1,"/custom_reset")[1] if k.startswith("admin_reset:verify:"))
                assert "СБРОСИТЬ КАСТОМЫ" in screen(i+1,1,verify)[0]
            prompt_reset(290)
            message(292,1,"no")
            assert "custom QA" in screen(293,1,"/start")[0]
            prompt_reset(294)
            assert "✅" in message(296,1,"СБРОСИТЬ КАСТОМЫ")["text"]
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                assert db.execute("SELECT id,telegram_id FROM users").fetchall()==before
                assert not db.execute("SELECT text_custom FROM pages WHERE page_key='main'").fetchone()[0]
            with sqlite3.connect(next(Path(work,"data").glob("custom-reset-*/vpn_bot.db"))) as db:
                assert db.execute("SELECT text_custom FROM pages WHERE page_key='main'").fetchone()==("custom QA",)
            assert "cmd_my_keys" in screen(297,1,"/start")[1]
            print("Confirmed customization reset, rejected phrase, snapshot and user preservation passed")
            assert "admin_cleanup:open" in screen(569,1,"admin_bot_settings")[1]
            assert "admin_cleanup:journal" in screen(570,1,"admin_cleanup:open")[1]
            assert "Журнал очистки" in screen(571,1,"admin_cleanup:journal")[0]
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                ids=[db.execute("INSERT INTO users(telegram_id,referral_code,created_at,personal_balance) VALUES(?,?,datetime('now','-366 days'),?)",
                     (99201+i,"old"+str(i),i)).lastrowid for i in range(2)]
            preview=screen(572,1,"admin_cleanup:preview")[0]
            assert "ID "+str(ids[0])+" ·" in preview and "ID "+str(ids[1])+" ·" not in preview,preview
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                assert db.execute("SELECT COUNT(*) FROM users WHERE id IN (?,?)",ids).fetchone()==(2,)
            print("Cleanup journal and read-only preview protect positive balances")
            assert "admin_coupon_batch" in screen(575,1,"admin_codes:coupon")[1]
            screen(576,1,"admin_coupon_batch")
            def click_form(i,body,op):
                keys=[b["callback_data"] for row in body["reply_markup"]["inline_keyboard"] for b in row]
                update(i,1,next(k for k in keys if k.endswith(":"+op)))
                return outgoing.get(timeout=10)[1]
            message(960,1,"20")
            message(961,1,"14")
            assert "Проверьте значение" in message(962,1,"501")["text"]
            first=click_form(964,message(963,1,"500"),"save")
            last=outgoing.get(timeout=10)[1]
            assert "<pre>" in first["text"] and "<pre>" in last["text"] and max(len(d["text"]) for d in (first,last)) < 4096
            assert "admin_codes:coupon:8" in screen(578,1,"admin_codes:coupon")[1]
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                assert db.execute("SELECT COUNT(DISTINCT code) FROM promo_codes WHERE source='admin_generated' AND activation_limit=1 AND snapshot_lifetime_days=14 AND discount_percent=20").fetchone()==(500,)
            screen(579,1,"admin_addpromo:promo")
            for i,v in enumerate(["Check123","25","0","0"]):
                body=message(965+i,1,v)
            detail=click_form(969,body,"save")
            assert "без срока" in detail["text"] and "∞" in detail["text"],detail
            change=next(b["callback_data"] for row in detail["reply_markup"]["inline_keyboard"] for b in row if b["callback_data"].endswith(":discount"))
            screen(581,1,change)
            assert "Скидка 33%" in message(582,1,"33")["text"]
            print("Batch of 500 single-use coupons, pagination, unlimited promo code and discount edit passed")
            title,keys=screen(970,1,"admin_addtariff")
            if "Название тарифа" not in title:
                screen(971,1,next(k for k in keys if ":pick:" in k))
            message(972,1,"Monthly QA")
            assert "Проверьте значение" in message(973,1,"-5")["text"]
            body=click_form(975,message(974,1,"199,90"),"pick:month")
            body=click_form(977,message(976,1,"2"),"pick:first_use")
            message(978,1,"100")
            body=click_form(980,message(979,1,"3"),"back")
            body=message(981,1,"4")
            assert "Monthly QA" in body["text"] and "первом подключении" in body["text"]
            click_form(982,body,"save")
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                assert db.execute("SELECT duration_days,price_minor,traffic_limit_gb,max_ips,activation_mode FROM tariffs WHERE name='Monthly QA'").fetchall()==[(60,19990,100,4,"first_use")]
                tariff=db.execute("SELECT id FROM tariffs WHERE name='Monthly QA'").fetchone()[0]
            _,keys=screen(1001,1,f"admin_field:term:{tariff}")
            screen(1002,1,next(k for k in keys if k.endswith(":pick:hour")))
            assert "✅" in click_form(1004,message(1003,1,"12"),"save")["text"]
            screen(1005,1,"admin_rate_edit")
            message(1006,1,"USD")
            click_form(1008,message(1007,1,"0.01"),"save")
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                assert db.execute("SELECT duration_value,duration_unit,activation_mode FROM tariffs WHERE id=?",(tariff,)).fetchone()==(12,"hour","first_use")
                assert db.execute("SELECT units_per_base FROM currency_rates WHERE target_currency='USD'").fetchone()
            print("Tariff creation, validation, editing and currency rates passed")
            screen(983,1,"admin_cfg:open:10")
            body=click_form(985,message(984,1,"Меню"),"choose:3")
            body=click_form(986,body,"default")
            assert "Подписка" in body["text"]
            body=click_form(987,body,"row")
            body=click_form(988,body,"choose:1")
            body=message(989,1,"Вопросы")
            assert "✅" in click_form(990,body,"save")["text"]
            screen(991,1,"admin_cfg:open:10")
            message(992,1,"-")
            screen(810, 87654, "/start")
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.execute("UPDATE users SET personal_balance=10000 WHERE telegram_id=87654")
                uid=db.execute("SELECT id FROM users WHERE telegram_id=87654").fetchone()[0]
                kid=db.execute("INSERT INTO vpn_keys(user_id,tariff_id,traffic_used,traffic_limit,max_ips_override,custom_name) VALUES(?,1,123,1073741824,2,'Phone')",(uid,)).lastrowid
                db.execute("UPDATE settings SET value='0' WHERE key='referral_enabled'")
            screen(1010,1,f"admin_k:custom:{uid}:{kid}")
            message(1011,1,"50")
            message(1012,1,"30")
            assert "50 ГиБ" in message(1013,1,"3")["text"]
            for idx,price in enumerate(["12,50","5","25"]):
                screen(820+2*idx,1,f"admin_cfg:open:{idx+30}")
                message(821+2*idx,1,price)
            home=screen(830,87654,"/start")[1]
            assert "cmd_buy" not in home and "cmd_trial" not in home
            for idx,kind in enumerate(["device","traffic"]):
                action=f"extra:{kid}:{kind}"
                assert action in screen(840+idx*4,87654,"cmd_my_keys")[1]
                options=screen(841+idx*4,87654,action)[1]
                confirm=next(x for x in options if x.startswith("charge:"))
                screen(842+idx*4,87654,confirm)
                screen(843+idx*4,87654,confirm)
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                assert db.execute("SELECT personal_balance FROM users WHERE id=?",(uid,)).fetchone()==(6250,)
                assert db.execute("SELECT max_ips_override,traffic_limit,traffic_used FROM vpn_keys WHERE user_id=?",(uid,)).fetchall()==[(3,6*1073741824,123)]
                assert db.execute("SELECT count(*) FROM balance_operations WHERE user_id=? AND reference_type='addon'",(uid,)).fetchone()==(2,)
                db.execute("UPDATE settings SET value='hwid' WHERE key='device_limit_mode'")
                fixture.devices=[{"id":17,"deviceModel":"Alpha","deviceOs":"Android"}]
                sid=db.execute("""INSERT INTO servers(name,host,port,web_base_path,login,password,protocol,api_token,panel_version)
                                  VALUES('Fixture','127.0.0.1',?,'/qa/','','','http','local','3.12.0')""",(fixture.server_port,)).lastrowid
                db.execute("UPDATE vpn_keys SET server_id=?,panel_email='phone',sub_id='qaPhone' WHERE id=?",(sid,kid))
            title, buttons = screen(1850,1,f"admin_k:show:{uid}:{kid}")
            assert title == "🔑 Подписка", title
            assert any(b.get("url","").endswith("/qaPhone") and b.get("style")=="success" for b in buttons.values()), buttons
            print("Subscription button without legacy link, media or instructions passed")
            assert f"devices:{kid}" in screen(850,87654,"cmd_my_keys")[1]
            action=f"device:{kid}:17"
            title, actions = screen(851,87654,f"devices:{kid}")
            assert action in actions and f"device:{kid}:18" not in actions and "Blocked" not in title
            # Expire after the user opened the list and the confirmation dialog.
            _, old_options = screen(854,87654,action)
            old_confirm = next(x for x in old_options if x.startswith("unlink:"))
            reads = fixture.device_reads
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.execute("UPDATE vpn_keys SET expires_at=datetime('now','-1 day') WHERE id=?", (kid,))
            for i, stale in enumerate([old_confirm, action, f"devices:{kid}"], 855):
                text, nav = screen(i,87654,stale)
                assert "Срок действия подписки истёк" in text and f"key:{kid}" in nav
                assert nav[f"renew:{kid}"]["text"] == "📈 Продлить подписку"
            assert fixture.devices and fixture.device_reads == reads
            with sqlite3.connect(Path(work,"data/vpn_bot.db")) as db:
                db.execute("UPDATE vpn_keys SET expires_at=NULL WHERE id=?", (kid,))
            print("Expired device menu and stale unlink blocked before panel requests")
            title,options=screen(852,87654,action)
            assert fixture.devices and "Alpha" in title
            confirm=next(x for x in options if x.startswith("unlink:"))
            assert action not in screen(853,87654,confirm)[1] and not fixture.devices
            print("Single card, paid quota and device, confirmation replay and HWID removal passed")
            mail_test(work)
            server_setup_test(work,fixture)
            assert "admin_base_currency_select:USD" in screen(1100,1,"admin_rates")[1]
            screen(1101,1,"admin_payment_rate_edit:USD")
            assert "0.01 USD" in message(1102,1,"0,01")["text"]
            dbpath=Path(work,"data/vpn_bot.db")
            with sqlite3.connect(dbpath) as db:
                db.execute("INSERT INTO referral_stats(referrer_id,referral_id,level,total_reward_minor) VALUES(?,?,1,1250)",(uid,protected))
                db.execute("INSERT INTO payments(order_id,user_id,period_days,purpose,status,payment_type,provider_confirmed_at) VALUES('qa-intent',?,0,'key_purchase','pending','cards',CURRENT_TIMESTAMP)",(uid,))
            screen(1103,1,"admin_base_currency_select:USD")
            assert "заблокирован" in message(1104,1,"100")["text"]
            with sqlite3.connect(dbpath) as db:
                db.execute("UPDATE payments SET provider_confirmed_at=NULL,balance_deduct_minor=100 WHERE order_id='qa-intent'")
                db.execute("INSERT INTO payment_effects(order_id,effect_name,status) VALUES('qa-intent','balance_debit','completed')")
            screen(1105,1,"admin_base_currency_select:USD")
            assert "положительное" in message(1106,1,"0")["text"]
            def preview_key(i,rate):
                body=message(i,1,rate)
                buttons=[b["callback_data"] for row in body["reply_markup"]["inline_keyboard"] for b in row]
                assert "admin_base_currency_confirm" in str(buttons),body
                return next(b for b in buttons if b.startswith("admin_base_currency_confirm:"))
            key=preview_key(1107,"100")
            with sqlite3.connect(dbpath) as db:
                assert db.execute("SELECT status FROM payments WHERE order_id='qa-intent'").fetchone()==("pending",)
                db.execute("UPDATE users SET personal_balance=6251 WHERE id=?",(uid,))
            assert "изменились" in screen(1108,1,key)[0]
            screen(1109,1,"admin_base_currency_select:USD")
            key=preview_key(1110,"100")
            result=screen(1111,1,key)[0]
            assert "✅" in result,result
            with sqlite3.connect(dbpath) as db:
                assert db.execute("SELECT personal_balance FROM users WHERE id=?",(uid,)).fetchone()==(64,)
                assert db.execute("SELECT status FROM payments WHERE order_id='qa-intent'").fetchone()==("canceled",)
                assert db.execute("SELECT total_reward_minor,reward_currency FROM referral_stats WHERE referrer_id=?",(uid,)).fetchone()==(13,"USD")
                assert db.execute("SELECT value FROM settings WHERE key='addon_device_price'").fetchone()==("0.13",)
                backup=db.execute("SELECT backup_path FROM base_currency_switches").fetchone()[0]
            with sqlite3.connect(Path(work,backup)) as saved:
                assert saved.execute("SELECT personal_balance FROM users WHERE id=?",(uid,)).fetchone()==(6251,)
            assert "2.00 USD" in screen(1112,1,f"admin_tariff:{tariff}")[0]
            screen(1113,1,"admin_base_currency_select:RUB")
            assert "✅" in screen(1115,1,preview_key(1114,"0,01"))[0]
            assert "200.00 RUB" in screen(1116,1,f"admin_tariff:{tariff}")[0]
            print("Base currency preview, blocking, stale confirmation, refund-safe conversion, backup and reverse passed")

        finally:
            process.terminate()
            process.wait(timeout=15)


if __name__ == "__main__":
    if sys.argv[1] == "--fixture":
        ThreadingHTTPServer(("127.0.0.1", 19283), Telegram).serve_forever()
    else:
        with ThreadingHTTPServer(("127.0.0.1", 0), Telegram) as fixture:
            threading.Thread(target=fixture.serve_forever, daemon=True).start()
            run(sys.argv[1],fixture)
