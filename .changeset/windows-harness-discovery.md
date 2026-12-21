---
"@scp-dev/cli": patch
---

On Windows, swarm now finds harnesses in PATH and PATHEXT order and runs npm-installed commands directly through Node or their native executable. Setup also records the paths needed to run an npm-installed swarm from desktop apps.
