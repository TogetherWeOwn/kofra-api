-- Removal notices that still have to be mailed. The row is written in the
-- transaction that removes the second factor and deleted once the mail is
-- accepted, so a lost answer or a restart only delays the notice. It holds no
-- address or text: both are read when the mail is sent. It goes with its
-- event, so account deletion and event retention cover it.
CREATE TABLE account_notices (
  event_id    TEXT PRIMARY KEY REFERENCES account_security_events (id) ON DELETE CASCADE,
  last_factor INTEGER NOT NULL CHECK (last_factor IN (0, 1)),
  last_try_at INTEGER NOT NULL DEFAULT 0           -- Unix milliseconds, 0 before the first try
) STRICT, WITHOUT ROWID;
