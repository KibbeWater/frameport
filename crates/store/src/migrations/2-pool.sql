-- A pool job goes to whichever worker is free first. `worker` is 'pool' until
-- one takes the current attempt.
ALTER TABLE jobs ADD COLUMN pool INTEGER NOT NULL DEFAULT 0;
