-- A Telegram token does not identify its provider. Require an explicit
-- re-enable for RUB cards previously configured to send YooKassa receipts.
UPDATE settings SET value='0' WHERE key='cards_enabled' AND value='1'
 AND (SELECT value FROM settings WHERE key='cards_currency')='RUB'
 AND coalesce((SELECT value FROM settings WHERE key='cards_yookassa_receipt'),'1')<>'0';

DELETE FROM settings WHERE key IN ('cards_yookassa_receipt','payment_admin_visible_yookassa_qr',
 'yookassa_qr_enabled','yookassa_shop_id','yookassa_secret_key');

-- Retain order identifiers and settlement history, but discard old checkout URLs.
UPDATE payment_provider_orders SET payment_url=NULL WHERE payment_type='yookassa_qr';

-- Preserve edited labels, layout and other providers in both sets of buttons.
UPDATE pages SET buttons_default=(
 SELECT json_group_array(json(value)) FROM json_each(pages.buttons_default)
 WHERE json_extract(value,'$.id') IS NOT 'btn_intent_provider_yookassa_qr'
) WHERE buttons_default LIKE '%btn_intent_provider_yookassa_qr%'
 AND CASE WHEN json_valid(buttons_default) THEN json_type(buttons_default)='array' END;
UPDATE pages SET buttons_custom=(
 SELECT json_group_array(json(value)) FROM json_each(pages.buttons_custom)
 WHERE json_extract(value,'$.id') IS NOT 'btn_intent_provider_yookassa_qr'
) WHERE buttons_custom LIKE '%btn_intent_provider_yookassa_qr%'
 AND CASE WHEN json_valid(buttons_custom) THEN json_type(buttons_custom)='array' END;
