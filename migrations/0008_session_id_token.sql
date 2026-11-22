-- The ID token of a session that began with "Sign in with Kutup". Signing out hands it to the
-- provider (id_token_hint), which then ends its own session without asking. NULL for passphrase
-- sessions and for sessions that began before this column existed.
ALTER TABLE sessions ADD COLUMN id_token TEXT;
