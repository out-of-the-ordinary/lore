---
type: fix
---

- `lore-server` (AWS store): Fixed a large push holding back every other request to the stores while its connections waited for name lookups. Each S3 and DynamoDB client now looks its endpoint's name up once for all the connections it opens, and uses the answer for 5 seconds, or a failure for 1 second. Endpoints given as IP addresses are not affected.
