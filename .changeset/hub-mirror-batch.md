---
"@scp-dev/hub": patch
---

A bridge's mirror reads the rows it names (each view's own, its former handle's and its parent's) in one statement and keeps them current as it writes, instead of reading each row two to four times; a full mirror's sweep of left-out rows builds their views from the rows it read.
