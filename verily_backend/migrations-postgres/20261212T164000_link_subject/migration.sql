-- Legacy external user IDs are partner input, never a source of subjects.
ALTER TABLE "verily_app_links" ADD COLUMN "subject" varchar(26) CHECK (length("subject") = 26);
CREATE UNIQUE INDEX "verily_app_links_subject_key" ON "verily_app_links" ("subject");
