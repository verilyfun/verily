# Export only stages independent of COPY . . so the workspace and its release
# target directory never consume the repository's Actions cache budget.
stages = ["tools", "mediapipe", "runtime-deps"]

target "server" {
  platforms = ["linux/amd64"]
  tags = ["verily-kit:local"]
  output = ["type=docker"]
  cache-from = [for stage in stages : "type=gha,scope=server-${stage}"]
}

# CI selects this group only on main. BuildKit shares the work with server.
target "cache" {
  matrix = { stage = stages }
  name = "cache-${stage}"
  target = stage
  platforms = ["linux/amd64"]
  output = ["type=cacheonly"]
  cache-from = ["type=gha,scope=server-${stage}"]
  cache-to = ["type=gha,scope=server-${stage},mode=min,ignore-error=true"]
}
