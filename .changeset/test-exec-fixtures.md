---
"@scp-dev/cli": patch
---

Native tests write their fake executables through a child shell, so a test that runs one can no longer fail with "Text file busy". No change to the CLI itself.
