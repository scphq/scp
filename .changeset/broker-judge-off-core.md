---
"@scp-dev/cli": patch
---

The native broker asks the relay judge's model with its core lock released. A judged `send` or `ask` is then checked again under the lock with the model's answers: the scope, the recipients and the policy are read anew, and a send whose recipients or policy changed meanwhile is judged again, or refused after a few tries. A shadow verdict is audited before the send answers, as before. Other requests no longer wait out a model call.
