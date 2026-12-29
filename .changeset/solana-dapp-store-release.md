---
verily_kit: patch
---

# Submit native Android releases to the Solana dApp Store

Adds a disabled-by-default release workflow that submits a signed APK only when
something the Android app links, or a pin it is built with, changed since the
listed build. A pull request with such a change now needs a new changeset that
gives `verily_kit` a major bump, and the release checks that every such commit
declared it before anything is submitted. A change CI can't place fails until a
rule covers it.
