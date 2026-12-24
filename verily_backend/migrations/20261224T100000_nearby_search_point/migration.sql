-- Nearby now searches with this column. It held the exact point and nothing
-- read it. Discovery may only use the centre of the public grid cell (0.005
-- degrees), so that is what it holds from here on. The exact point stays in
-- "latitude" and "longitude" for place checks.
--
-- SQLite can't build a GeoPackage point in SQL, and only local databases use
-- it, so an existing action joins Nearby again when it is next saved.
UPDATE "action_places" SET "location" = NULL;
ALTER TABLE "action_places" RENAME COLUMN "location" TO "search_point";

-- The R*Tree the schema's spatial index needs. Earlier migrations left it out.
CREATE TABLE "rtree_action_places_search_point_rows" (
	"lk_row" INTEGER PRIMARY KEY,
	"id" BLOB NOT NULL,
	CONSTRAINT "rtree_action_places_search_point_rows_key" UNIQUE ("id")
) STRICT;
CREATE VIRTUAL TABLE "rtree_action_places_search_point" USING rtree(id, minx, maxx, miny, maxy);
INSERT INTO "rtree_action_places_search_point_rows" ("id") SELECT "id" FROM "action_places";
CREATE TRIGGER "rtree_action_places_search_point_insert" AFTER INSERT ON "action_places" BEGIN
	INSERT INTO "rtree_action_places_search_point_rows" ("id") VALUES (new."id");
	INSERT INTO "rtree_action_places_search_point" (id, minx, maxx, miny, maxy) SELECT "lk_row", ST_MinX(new."search_point"), ST_MaxX(new."search_point"), ST_MinY(new."search_point"), ST_MaxY(new."search_point") FROM "rtree_action_places_search_point_rows" WHERE "id" = new."id" AND new."search_point" IS NOT NULL AND NOT ST_IsEmpty(new."search_point");
END;
CREATE TRIGGER "rtree_action_places_search_point_update" AFTER UPDATE OF "search_point", "id" ON "action_places" BEGIN
	DELETE FROM "rtree_action_places_search_point" WHERE id = (SELECT "lk_row" FROM "rtree_action_places_search_point_rows" WHERE "id" = old."id");
	UPDATE "rtree_action_places_search_point_rows" SET "id" = new."id" WHERE "id" = old."id";
	INSERT INTO "rtree_action_places_search_point" (id, minx, maxx, miny, maxy) SELECT "lk_row", ST_MinX(new."search_point"), ST_MaxX(new."search_point"), ST_MinY(new."search_point"), ST_MaxY(new."search_point") FROM "rtree_action_places_search_point_rows" WHERE "id" = new."id" AND new."search_point" IS NOT NULL AND NOT ST_IsEmpty(new."search_point");
END;
CREATE TRIGGER "rtree_action_places_search_point_delete" AFTER DELETE ON "action_places" BEGIN
	DELETE FROM "rtree_action_places_search_point" WHERE id = (SELECT "lk_row" FROM "rtree_action_places_search_point_rows" WHERE "id" = old."id");
	DELETE FROM "rtree_action_places_search_point_rows" WHERE "id" = old."id";
END;
