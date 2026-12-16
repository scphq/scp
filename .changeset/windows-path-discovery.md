---
"@scp-dev/cli": patch
---

Fix executable discovery on Windows by respecting the native PATH delimiter and finding `.exe` executables without an explicit extension.
