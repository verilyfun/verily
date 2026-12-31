---
verily_kit: major
---

# Show and take dates in the person's own time

Every date in the app was in UTC. Now it is in the time zone of whoever reads
or types it. The phone app gets the `localization` plugin, which says what that
zone is called, so it needs a new build. An app from before it keeps showing
UTC, with the word beside the time.
