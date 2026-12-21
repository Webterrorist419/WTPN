-- Account ids are already independent of Telegram. Keep existing rows intact.
CREATE TABLE contact(
 user_id INTEGER PRIMARY KEY REFERENCES users ON DELETE CASCADE,
 email TEXT UNIQUE COLLATE NOCASE, language TEXT NOT NULL DEFAULT '',
 telegram INTEGER NOT NULL DEFAULT 1, mail INTEGER NOT NULL DEFAULT 1,
 subscription INTEGER NOT NULL DEFAULT 1, news INTEGER NOT NULL DEFAULT 0, ads INTEGER NOT NULL DEFAULT 0,
 unsubscribe TEXT UNIQUE, verified_at INTEGER);
CREATE TABLE otp(
 email TEXT PRIMARY KEY, digest TEXT NOT NULL, owner INTEGER NOT NULL, sent INTEGER NOT NULL,
 attempts INTEGER NOT NULL DEFAULT 0, challenge TEXT NOT NULL);
CREATE TABLE mail_runs(
 id INTEGER PRIMARY KEY, state TEXT NOT NULL, audience TEXT NOT NULL, channel TEXT NOT NULL,
 topic TEXT NOT NULL, material TEXT NOT NULL, starts INTEGER NOT NULL, created INTEGER DEFAULT(unixepoch()));
CREATE TABLE mail_queue(
 id INTEGER PRIMARY KEY, user_id INTEGER REFERENCES users ON DELETE CASCADE,
 email TEXT, kind TEXT NOT NULL, payload TEXT NOT NULL DEFAULT '{}', priority INTEGER NOT NULL DEFAULT 1,
 state TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0, due INTEGER DEFAULT(unixepoch()),
 campaign INTEGER REFERENCES mail_runs ON DELETE CASCADE, channel TEXT NOT NULL DEFAULT 'email',
 unique_ref TEXT UNIQUE, created INTEGER DEFAULT(unixepoch()), UNIQUE(campaign,user_id,channel));
CREATE INDEX mail_pending ON mail_queue(state,priority,due);
CREATE TABLE free_keys(
 key_id INTEGER PRIMARY KEY REFERENCES vpn_keys ON DELETE CASCADE, reset_at INTEGER, replaced INTEGER);
CREATE TABLE free_claims(identity TEXT PRIMARY KEY, owner INTEGER NOT NULL);

CREATE TRIGGER mail_link AFTER UPDATE OF telegram_id ON users WHEN NEW.telegram_id IS NOT OLD.telegram_id BEGIN
 INSERT INTO mail_queue(user_id,kind) SELECT user_id,CASE WHEN NEW.telegram_id IS NULL THEN 'security' ELSE 'telegram' END FROM contact WHERE user_id=NEW.id AND email IS NOT NULL;
END;
CREATE TABLE login_devices(
 user_id INTEGER NOT NULL REFERENCES users ON DELETE CASCADE,
 token_hash TEXT NOT NULL, expires INTEGER NOT NULL, PRIMARY KEY(user_id,token_hash));
CREATE TRIGGER mail_credentials AFTER UPDATE OF version ON account_credentials BEGIN
 INSERT INTO mail_queue(user_id,kind) SELECT user_id,'security' FROM contact WHERE user_id=NEW.user_id AND email IS NOT NULL;
END;
CREATE TRIGGER mail_provision AFTER UPDATE OF sub_id ON vpn_keys WHEN (OLD.sub_id IS NULL OR OLD.sub_id='') AND length(NEW.sub_id)>0 BEGIN
 INSERT INTO mail_queue(user_id,kind,payload) SELECT user_id,'issued',json_object('key',NEW.id) FROM contact WHERE user_id=NEW.user_id AND email IS NOT NULL;
END;
CREATE TRIGGER mail_paid_insert AFTER INSERT ON payments WHEN NEW.status='paid' AND NEW.payment_type!='trial' BEGIN
 INSERT INTO mail_queue(user_id,kind,payload) SELECT user_id,CASE WHEN NEW.purpose='balance_topup' THEN 'balance' WHEN NEW.purpose='key_renewal' THEN 'renewed' ELSE 'paid' END,json_object('payment',NEW.id) FROM contact WHERE user_id=NEW.user_id AND email IS NOT NULL;
END;
CREATE TRIGGER mail_paid AFTER UPDATE OF status ON payments WHEN NEW.status<>OLD.status AND NEW.status IN ('paid','failed','canceled','expired') BEGIN
 INSERT INTO mail_queue(user_id,kind,payload) SELECT user_id,CASE WHEN NEW.status!='paid' THEN 'failed' WHEN NEW.purpose='balance_topup' THEN 'balance' WHEN NEW.purpose='key_renewal' THEN 'renewed' ELSE 'paid' END,json_object('payment',NEW.id) FROM contact WHERE user_id=NEW.user_id AND email IS NOT NULL;
END;
