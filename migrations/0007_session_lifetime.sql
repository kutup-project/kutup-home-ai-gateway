-- Sessions that began with "Sign in with Kutup" end at a fixed time (oidc_session_hours),
-- however active they are, so group changes at the provider (admin rights) reach this app.
-- NULL = no fixed end (passphrase sessions).
ALTER TABLE sessions ADD COLUMN absolute_expires_at INTEGER;

-- Sessions that exist now: those of accounts without a local passphrase began with Kutup.
-- They stay valid for one more day.
UPDATE sessions SET absolute_expires_at = CAST(strftime('%s', 'now') AS INTEGER) + 86400
WHERE user_id IN (SELECT id FROM users WHERE password_hash = '!');
