---
type: fix
---

- `lore-server`: A payload read from the durable store that takes longer than the request's handler timeout is now kept: it is written to the local cache, and a client asking again joins it. Before, its result was thrown away and each retry read the payload anew, so once reads queued for longer than the timeout, as in a large clone from a slow or rate limited store, no uncached content was served at all.
