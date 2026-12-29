-- Schema version 54: what a player lets the HTTP API show of it (`crate::visibility`): a profile nobody sees until its
-- player shows it, and whether the leaderboards leave it off.
ALTER TABLE accounts ADD COLUMN public_profile INTEGER NOT NULL DEFAULT 0 CHECK (public_profile IN (0, 1));
ALTER TABLE accounts ADD COLUMN off_boards INTEGER NOT NULL DEFAULT 0 CHECK (off_boards IN (0, 1));
