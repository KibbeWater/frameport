-- Members of a network tell each other which devices joined or left.
ALTER TABLE peers ADD COLUMN revoked_at TEXT;
ALTER TABLE peers ADD COLUMN introduced_by TEXT;
