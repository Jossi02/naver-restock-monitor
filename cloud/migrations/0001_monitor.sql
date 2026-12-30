-- No credentials, cookies or store responses are persisted.
CREATE TABLE members (
  email TEXT PRIMARY KEY NOT NULL,
  added INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE targets (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  url TEXT NOT NULL,
  variant TEXT NOT NULL,
  state TEXT NOT NULL DEFAULT 'unknown' CHECK(state IN ('unknown','out','in')),
  confirmed TEXT CHECK(confirmed IN ('out','in')),
  revision INTEGER NOT NULL DEFAULT 0,
  checked INTEGER,
  UNIQUE(url,variant)
);

CREATE TABLE watches (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  email TEXT NOT NULL REFERENCES members(email) ON DELETE CASCADE,
  target INTEGER NOT NULL REFERENCES targets(id),
  label TEXT NOT NULL,
  muted INTEGER NOT NULL DEFAULT 0,
  UNIQUE(email,target)
);
CREATE INDEX by_target ON watches(target);

-- Enforce the per-account limit in the inserting transaction, also for concurrent requests.
CREATE TRIGGER watch_limit BEFORE INSERT ON watches
WHEN (SELECT count(*) FROM watches WHERE email=NEW.email) >= 20
BEGIN
  SELECT RAISE(ABORT, 'watch limit');
END;
CREATE TRIGGER remove_unused AFTER DELETE ON watches
BEGIN
  DELETE FROM targets WHERE id=OLD.target AND NOT EXISTS
    (SELECT 1 FROM watches WHERE target=OLD.target);
END;

CREATE TABLE devices (
  email TEXT PRIMARY KEY NOT NULL REFERENCES members(email) ON DELETE CASCADE,
  endpoint TEXT UNIQUE NOT NULL,
  p256dh TEXT NOT NULL,
  auth TEXT NOT NULL
);

-- Keep the most recent restock per watch, independent of delivery and read state.
CREATE TABLE alerts (
  watch INTEGER PRIMARY KEY REFERENCES watches(id) ON DELETE CASCADE,
  revision INTEGER NOT NULL,
  created INTEGER NOT NULL,
  seen INTEGER NOT NULL DEFAULT 0,
  due INTEGER,
  attempts INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX ready ON alerts(due) WHERE due IS NOT NULL;

CREATE TRIGGER notify AFTER UPDATE OF state ON targets
WHEN OLD.confirmed='out' AND NEW.state='in'
BEGIN
  INSERT INTO alerts(watch,revision,created,due)
    SELECT w.id,NEW.revision,NEW.checked,CASE WHEN d.email IS NOT NULL THEN unixepoch() END
    FROM watches w LEFT JOIN devices d ON d.email=w.email
    WHERE w.target=NEW.id AND w.muted=0
    ON CONFLICT(watch) DO UPDATE SET revision=excluded.revision, created=excluded.created,
      seen=0, due=excluded.due, attempts=0;
END;
CREATE TRIGGER cancel_push AFTER UPDATE OF state ON targets
WHEN NEW.state!='in'
BEGIN
  UPDATE alerts SET due=NULL WHERE due IS NOT NULL AND watch IN
    (SELECT id FROM watches WHERE target=NEW.id);
END;
CREATE TRIGGER mute_push AFTER UPDATE OF muted ON watches
WHEN NEW.muted=1
BEGIN
  UPDATE alerts SET due=NULL WHERE watch=NEW.id;
END;
CREATE TRIGGER forget_device AFTER DELETE ON devices
BEGIN
  UPDATE alerts SET due=NULL WHERE due IS NOT NULL AND watch IN
    (SELECT id FROM watches WHERE email=OLD.email);
END;
