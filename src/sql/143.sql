-- Remove mail delivery and email/embedded login data. Keep Telegram opt-outs.
DROP TRIGGER mail_link;
DROP TRIGGER mail_credentials;
DROP TRIGGER mail_provision;
DROP TRIGGER mail_paid_insert;
DROP TRIGGER mail_paid;
DROP TABLE mail_queue;
DROP TABLE mail_runs;
DROP TABLE otp;
DROP TABLE login_devices;
DROP TABLE telegram_login_challenges;
DROP TABLE account_email_tokens;
ALTER TABLE account_credentials DROP COLUMN recovery_email;
CREATE TABLE telegram_preferences(
 user_id INTEGER PRIMARY KEY REFERENCES users ON DELETE CASCADE,
 telegram INTEGER NOT NULL DEFAULT 1, subscription INTEGER NOT NULL DEFAULT 1);
INSERT INTO telegram_preferences SELECT user_id,telegram,subscription FROM contact;
DROP TABLE contact;
DELETE FROM settings WHERE key GLOB 'mail_*' OR key GLOB 'smtp_*'
 OR key IN ('web_recovery_email_enabled','web_telegram_login_enabled');
UPDATE account_sessions SET revoked_at=unixepoch() WHERE revoked_at IS NULL
 AND (source!='site' OR authentication_method!='password');
UPDATE account_credentials SET recovery_hash=NULL;
CREATE UNIQUE INDEX recovery_file_lookup ON account_credentials(recovery_hash) WHERE recovery_hash IS NOT NULL;

-- This timestamp survives deletion of a key. Traffic, sign-ins, server changes
-- and resetting a quota are deliberately not renewals.
ALTER TABLE users ADD COLUMN last_subscription_at INTEGER;
UPDATE users SET last_subscription_at=(
 SELECT max(stamp) FROM (
   SELECT unixepoch(created_at) AS stamp FROM vpn_keys WHERE user_id=users.id
   UNION ALL SELECT unixepoch(created_at) FROM key_operation_log WHERE user_id=users.id
     AND operation_type IN ('issue','extend','renew','switch')
   UNION ALL SELECT unixepoch(coalesce(fulfilled_at,paid_at,created_at)) FROM payments
     WHERE user_id=users.id AND status='paid' AND purpose IN ('trial','key_purchase','key_renewal')
 ));
CREATE TRIGGER wtpn_issued AFTER INSERT ON vpn_keys BEGIN
 UPDATE users SET last_subscription_at=max(coalesce(last_subscription_at,0),coalesce(unixepoch(NEW.created_at),unixepoch()))
 WHERE id=NEW.user_id;
END;
CREATE TRIGGER wtpn_renewed AFTER INSERT ON key_operation_log
 WHEN NEW.operation_type IN ('issue','extend','renew','switch') BEGIN
 UPDATE users SET last_subscription_at=max(coalesce(last_subscription_at,0),coalesce(unixepoch(NEW.created_at),unixepoch()))
 WHERE id=NEW.user_id;
END;
CREATE INDEX annual_cleanup ON users(coalesce(last_subscription_at,unixepoch(created_at))) WHERE merged_into_user_id IS NULL;
INSERT OR REPLACE INTO settings(key,value) VALUES ('account_cleanup_enabled','1'),
 ('account_cleanup_days','365'),('account_cleanup_interval','1');
