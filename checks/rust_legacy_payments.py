"""Legacy adapters create the actual order records before the Rust process exists."""
import asyncio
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
from urllib.request import urlopen
from rust_compare import auth, connection, migrations, config
from rust_telegram import Telegram, ThreadingHTTPServer, incoming, outgoing
from database.db_payment_intents import create_payment_intent_record, update_payment_intent_quote
from database.db_payment_providers import save_payment_provider_order
from database.db_order_terms import save_payment_order_pricing


def invoice(uid, purchase):
    purpose = "key_purchase" if purchase else "balance_topup"
    _, order = create_payment_intent_record(user_id=uid,purpose=purpose,purpose_data={},
        description="Existing purchase",nominal_amount_minor=12000,base_currency="RUB",
        success_target={},cancel_target={},tariff_id=2 if purchase else None,period_days=30 if purchase else None)
    assert update_payment_intent_quote(order,payment_type="stars",payable_amount_minor=11000 if purchase else 12000,
        charge_amount="100",charge_currency="XTR",rate_snapshot={})
    assert save_payment_order_pricing(order,{"final_amount":100,"charge_currency":"XTR"})
    assert save_payment_provider_order(order_id=order,provider_id="stars",payment_type="stars",provider_payment_id=order,
        payment_url="https://t.me/$test",purpose=purpose,charge_amount="100",charge_currency="XTR")
    return order


async def run():
    with tempfile.TemporaryDirectory() as work, ThreadingHTTPServer(("127.0.0.1",0),Telegram) as fixture:
        root=Path(work)
        (root/"data").mkdir()
        connection.DB_PATH=root/"data/vpn_bot.db"
        migrations.run_migrations()
        password=secrets.token_urlsafe(24)
        uid=(await auth.register(login="buyer",password=password,confirm_password=password,accept_terms=True,ip="127.0.0.1"))["account_id"]
        with connection.get_db() as db:
            db.execute("UPDATE users SET telegram_id=42,personal_balance=3000 WHERE id=?",(uid,))
            db.execute("INSERT INTO tariffs(name,duration_days,group_id,traffic_limit_gb,price_minor,max_ips) VALUES('Before',30,1,7,12000,3)")
        old=invoice(uid,True)
        partial=invoice(uid,False)
        with connection.get_db() as db:
            db.execute("UPDATE tariffs SET name='After',duration_days=60,max_ips=8,traffic_limit_gb=12 WHERE id=2")
            db.execute("UPDATE payments SET balance_deduct_minor=1000 WHERE order_id=?",(old,))
            db.execute("""UPDATE payments SET provider_confirmed_at=CURRENT_TIMESTAMP,fulfillment_status='failed',
                          created_at=datetime('now','-2 hours') WHERE order_id=?""",(partial,))
        with socket.socket() as sock:
            sock.bind(("127.0.0.1",0))
            port=sock.getsockname()[1]
        (root/"rust-config.json").write_text(json.dumps({"language":"ru","bot_token":config.BOT_TOKEN,
            "admin_ids":[1],"database":"data/vpn_bot.db","telegram_api":[f"http://127.0.0.1:{fixture.server_port}"],
            "telegram_oauth":["https://oauth.telegram.org"],"web_port":port}))
        threading.Thread(target=fixture.serve_forever,daemon=True).start()
        proc=subprocess.Popen([str(Path(sys.argv[1]).resolve())],cwd=work)
        try:
            for _ in range(150):
                assert proc.poll() is None
                try:
                    with urlopen(f"http://127.0.0.1:{port}/health",timeout=1) as r:
                        assert json.load(r)["ready"]
                        break
                except OSError:
                    time.sleep(.1)
            for i in [31,32]:
                incoming.put({"update_id":i,"message":{"message_id":i,"chat":{"id":42,"type":"private"},"from":{"id":42},
                    "successful_payment":{"currency":"XTR","total_amount":100,"invoice_payload":old,
                                          "telegram_payment_charge_id":"old-payment"}}})
                for _ in range(4):
                    method,payload=outgoing.get(timeout=8)
                    if method=="sendMessage" and payload.get("chat_id")==42:
                        break
                else:
                    raise AssertionError("no response")
            with sqlite3.connect(connection.DB_PATH) as c:
                rows=c.execute("SELECT status,fulfillment_status FROM payments ORDER BY id").fetchall()
                assert rows==[("paid","completed")]*2,rows
                assert c.execute("SELECT personal_balance FROM users WHERE id=?",(uid,)).fetchone()==(14000,)
                assert c.execute("SELECT count(*) FROM balance_operations WHERE user_id=?",(uid,)).fetchone()==(2,)
                assert c.execute("""SELECT count(*),traffic_limit,json_extract(tariff_json,'$.max_ips'),round(julianday(expires_at)-julianday('now'))
                       FROM vpn_keys k JOIN key_entitlements e ON e.key_id=k.id""").fetchone()==(1,7*1073741824,3,30)
                assert c.execute("PRAGMA integrity_check").fetchone()==("ok",)
            print("Original pending purchase, frozen tariff, legacy balance hold, replay and interrupted credit passed")
        finally:
            proc.terminate()
            proc.wait(timeout=15)
            fixture.shutdown()

if __name__=="__main__":
    asyncio.run(run())
