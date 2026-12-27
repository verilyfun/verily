-- Finds an App's user without reading all of its links. The index isn't unique:
-- old links can share a user id, and the code tells them apart. It also finds
-- every row of an App, so the narrower one isn't needed.
--
-- Each table has a migration of its own, and so a transaction. Requests take
-- several of these tables in an order that no single migration could follow.
-- Here, too, the table is locked for readers first.
DROP INDEX "verily_app_links_app_id_idx";
CREATE INDEX "verily_app_links_app_id_external_user_id_idx" ON "verily_app_links" ("app_id", "external_user_id");
