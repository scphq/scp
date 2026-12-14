---
"@scp-dev/broker": patch
"@scp-dev/hub": patch
---

The local broker now records Objectives asks with their requests so immediate replies count as answers, including after review. If recording fails, the request stays unsent and can be retried.
