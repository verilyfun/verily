-- Nearby now searches with this column and its index. It held the exact point
-- and nothing read it. Discovery may only use the centre of the public grid
-- cell (0.005 degrees), so that is what it holds from here on. The exact point
-- stays in "latitude" and "longitude" for place checks.
ALTER TABLE "action_places" RENAME COLUMN "location" TO "search_point";
ALTER INDEX "action_places_location_gist_idx" RENAME TO "action_places_search_point_gist";

-- Rounds half away from zero, as `MapCell::rounded` does.
UPDATE "action_places"
SET "search_point" = ST_SetSRID(ST_MakePoint(
	sign("longitude") * floor(abs("longitude" * 200) + 0.5) / 200,
	sign("latitude") * floor(abs("latitude" * 200) + 0.5) / 200
), 4326)::geography
WHERE "latitude" IS NOT NULL AND "longitude" IS NOT NULL;

COMMENT ON COLUMN "action_places"."search_point" IS 'The centre of the point''s public grid cell. All that discovery may filter or order by.';
