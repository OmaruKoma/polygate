-- The concrete upstream model an alias was routed to, when the provider reports
-- it out of band (DuMate `X-Dumate-Gw-Realmodel`). NULL for providers that do
-- not expose it and for every row written before this migration.
ALTER TABLE request_logs ADD COLUMN real_model TEXT;