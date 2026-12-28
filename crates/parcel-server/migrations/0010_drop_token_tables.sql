-- The tables of Parcel's own API tokens (`pcl_…`) and device login, which
-- v2026.12.27.2 stopped reading and writing: sign-in from the command line is
-- the provider's since.
--
-- NOT additive, on purpose, like 0005: a revision from before v2026.12.27.2
-- can't take a `pcl_` token, start a login or finish its garbage collection
-- without them. So before the deploy that applies this, both the revision
-- that serves and the one it would go back to have to be v2026.12.27.2 or
-- later. Nothing brings the rows back; they are hashes, names and dates of
-- tokens and logins that no longer work.
--
-- Each table has a foreign key to `users`, so dropping it needs `users` to
-- itself for a moment, and while it waits for that, every other query on
-- `users` waits behind it: all sign-ins, nearly every request. So it gives up
-- after 5 seconds. Everything here is one transaction with the ledger's row:
-- a run that gives up changes nothing and can simply be repeated.
--
-- No IF EXISTS and no CASCADE: a table that isn't there, or that something
-- else depends on, is a database this wasn't written for.

SET LOCAL lock_timeout = '5s';

DROP TABLE device_authorizations;
DROP TABLE api_tokens;
