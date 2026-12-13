"""Isolated native module, file boundary, Mini App invoice and webhook replay tests."""
import hashlib
import hmac
import json
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlencode
from urllib.request import Request, urlopen
from urllib.error import HTTPError

from rust_smoke import Browser, bot, origin
from rust_telegram import Telegram, ThreadingHTTPServer, outgoing, screen


def session(base, user):
    client = Browser(base)
    fields = {"user": json.dumps({"id": user}), "auth_date": str(int(time.time()))}
    key = hmac.digest(b"WebAppData",bot.encode(),"sha256")
    fields["hash"] = hmac.digest(key, "\n".join(f"{k}={v}" for k,v in sorted(fields.items())).encode(),"sha256").hex()
    assert client.call("auth/telegram",{"init_data":urlencode(fields)})["source"]=="mini_app"
    return client


def verify(work, base, secret, payments):
    dbpath = work/"data/vpn_bot.db"
    with sqlite3.connect(dbpath) as c:
        for key,value in [("custom_extensions_enabled","1"),("stars_enabled","1"),("referral_enabled","1"),("referral_reward_type","balance")]:
            c.execute("INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)",(key,value))
    a,b=session(base,11),session(base,12)
    assert a.call("bootstrap")["modules"][0]["id"]=="qa"
    route="modules/qa/"
    query=route+"queries/test"
    operation=route+"operations/update"
    assert not a.call(query)["result"]
    first=a.call(operation,{"n":1},idem="once")
    assert first["result"]==42 and a.call(operation,{"n":1},idem="once")==first
    a.call(operation,{"n":2},idem="once",expected=409)
    status=route+"operations/"+first["operation_id"]
    assert a.call(status)["state"]=="completed"
    b.call(status,expected=404)
    assert a.call(query)["result"] and not b.call(query)["result"]
    a.call(route+"queries/unknown",expected=404)
    def headers(browser):
        return {"Cookie":"; ".join(k+"="+v for k,v in browser.cookies.items()),"X-CSRF-Token":browser.csrf,"Origin":origin}
    files=base+"/api/v1/"+route+"files"
    data=b"opaque\x00bytes"*6600
    payload=b'--form\r\nContent-Disposition: form-data; name="file"; filename="qa.bin"\r\nContent-Type: application/octet-stream\r\n\r\n'+data+b'\r\n--form--\r\n'
    with urlopen(Request(files,payload,{**headers(a),"Content-Type":"multipart/form-data; boundary=form"})) as r:
        file_id=json.load(r)["file_id"]
    with urlopen(Request(files+"/"+file_id,headers=headers(a))) as r:
        assert r.read()==data
    b.call(route+"files/"+file_id,expected=404)
    assert "module:qa:more:yes" in screen(501,11,"/test")[1]
    assert screen(502,11,"module:qa:more:yes")[0]=="ok"
    print("Native commands, queries, callbacks, operations, replay and file ownership passed")
    raw=json.dumps({"event_id":"123","reference":"test","value":2}).encode()
    stamp=str(int(time.time()))
    signature=hmac.digest(secret,(stamp+".qa.delivery.").encode()+raw,"sha256").hex()
    def hook(sig):
        with urlopen(Request(base+"/webhooks/modules/qa/delivery",raw,
              {"X-Webhook-Signature":sig,"X-Webhook-Timestamp":stamp,"Content-Type":"application/json"})) as r:
            return json.load(r)
    try:
        hook("00")
        raise AssertionError("invalid signature accepted")
    except HTTPError as e:
        assert e.code==403
    assert not hook(signature)["duplicate"] and hook(signature)["duplicate"]
    with sqlite3.connect(dbpath) as c:
        c.execute("INSERT INTO core_events VALUES('evt','key.expired','1',CURRENT_TIMESTAMP,'{}')")
    for _ in range(120):
        with sqlite3.connect(dbpath) as c:
            tasks=c.execute("SELECT COUNT(*) FROM extension_scheduled_tasks WHERE state='completed'").fetchone()[0]
            events=c.execute("SELECT COUNT(*) FROM extension_event_deliveries WHERE state='completed'").fetchone()[0]
        if (tasks,events)==(2,1): break
        time.sleep(.1)
    assert (tasks,events)==(2,1),(tasks,events)
    print("Signed webhook, deduplication, delayed task and event handler passed")
    q=a.call("quotes",{"purpose":"balance_topup","nominal_amount_minor":12000,"payment_type":"stars"},idem="quote")
    order=a.call("orders",{"quote_id":q["quote_id"]},idem="invoice")
    method,invoice=outgoing.get(timeout=5)
    assert method=="createInvoiceLink" and "chat_id" not in invoice
    assert order["payment_url"]=="https://t.me/$test-"+invoice["payload"]
    assert a.call("orders",{"quote_id":q["quote_id"]},idem="invoice")["payment_url"]==order["payment_url"]
    assert outgoing.empty()
    print("Mini App Stars invoice creation and link reuse passed")
    q=a.call("quotes",{"purpose":"balance_topup","nominal_amount_minor":12500,"payment_type":"ext_qa"},idem="externalQuote")
    payment=a.call("orders",{"quote_id":q["quote_id"]},idem="externalPayment")
    assert payment["status"]=="pending" and payment["payment_url"]=="https://example.invalid/"+payment["order_id"]
    def notify(key):
        with urlopen(Request(payments+"/qa",payment["order_id"].encode(),{"X-Yadreno-Webhook-Secret":key}),timeout=10) as r:
            return json.load(r)
    try:
        notify("invalid")
        raise AssertionError("incorrect webhook key accepted")
    except HTTPError as e:
        assert e.code==403
    assert a.call("orders/"+payment["order_id"])["status"]=="pending"
    for _ in range(2):
        assert notify(secret.hex())["status"]=="paid"
    with sqlite3.connect(dbpath) as c:
        assert c.execute("SELECT personal_balance FROM users WHERE telegram_id=11").fetchone()==(12500,)
    print("Custom payment, rejected webhook key, independent order lookup and exactly one credit passed")


def main():
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1",0),Telegram) as fixture:
        work=Path(tmp)
        folder=work/"custom_extensions/qa"
        folder.mkdir(parents=True)
        executable=folder/"module"
        subprocess.run(["rustc","--edition=2021","checks/rust_module_fixture.rs","-o",str(executable)],check=True)
        executable.chmod(0o755)
        secret=secrets.token_bytes(32)
        (folder/"webhook.key").write_bytes(secret)
        (folder/"payment.key").write_text(secret.hex())
        (folder/"rust.json").write_text(json.dumps({"id":"qa","protocol":1,"version":"1",
             "sha256":hashlib.sha256(executable.read_bytes()).hexdigest(),"operations":["update"],"queries":["test"],
             "uploads":True,"commands":["test"],"callbacks":["more"],"webhooks":["delivery"],
             "payment":{"label":"QA payments","currency":"RUB","topup":True,"webhook":True},
             "tasks":["task"],"events":{"key.expired":"expire"}}))
        (folder/"rust.json").chmod(0o644)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1",0))
            port=sock.getsockname()[1]
        base=f"http://127.0.0.1:{port}"
        (work/"rust-config.json").write_text(json.dumps({"language":"ru","bot_token":bot,"admin_ids":[1],
            "database":"data/vpn_bot.db","telegram_api":[f"http://127.0.0.1:{fixture.server_port}"],
            "telegram_oauth":["https://oauth.telegram.org"],"web_origin":origin,"web_port":port}))
        threading.Thread(target=fixture.serve_forever,daemon=True).start()
        subprocess.run([str(Path(sys.argv[1]).resolve()),"--check"],cwd=work,check=True)
        with socket.socket() as sock:
            sock.bind(("127.0.0.1",0))
            payment_port=sock.getsockname()[1]
        with sqlite3.connect(work/"data/vpn_bot.db") as db:
            for k,v in [("custom_extensions_enabled","1"),("custom_payment_webhooks_enabled","1"),("custom_payment_webhooks_host","127.0.0.1"),("custom_payment_webhooks_path_prefix","/custom-payment-webhook"),("custom_payment_webhooks_port",str(payment_port))]:
                db.execute("INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)",(k,v))
        process=subprocess.Popen([str(Path(sys.argv[1]).resolve())],cwd=work)
        try:
            for _ in range(120):
                assert process.poll() is None
                try:
                    with urlopen(base+"/health",timeout=1) as r:
                        assert json.load(r)["ready"]
                        break
                except OSError:
                    time.sleep(.1)
            verify(work,base,secret,f"http://127.0.0.1:{payment_port}/custom-payment-webhook")
        finally:
            process.terminate()
            process.wait(timeout=15)
            fixture.shutdown()

if __name__=="__main__":
    main()
