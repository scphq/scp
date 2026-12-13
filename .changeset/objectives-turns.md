---
"@scp-dev/broker": patch
"@scp-dev/cli": patch
"@scp-dev/core": patch
"@scp-dev/hub": patch
"scp-relay": patch
---

An Objectives chat turn or ask now saves its identifying details with the message, including when a judge releases it. A storage failure can no longer leave an untagged turn that the chat launcher skips. A hold missing its Objectives record can still be refused or expire.

The broker and hub retry failed live Objectives notifications without repeating completed ones. They log and drop an entry only after 20 failures at least one second apart. The hub retries each recipient independently, so a failed route cannot hold up other recipients. New requests do not delay a pending hub retry. The native broker skips pending retries during shutdown.

The hosted relay retries failed live deliveries, dashboard events and chat messages, and chat starts and stops, at most once per second, logging and dropping each notification after 20 failures. It retried only dashboard updates, and only twice.
