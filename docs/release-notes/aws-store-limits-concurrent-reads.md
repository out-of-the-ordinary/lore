---
type: feature
---

- `lore-server` (AWS store): `s3_max_concurrent_reads` under `[plugins.aws.immutable_store]` sets the most payloads the immutable store reads from S3 at once. Further reads wait their turn, and a read the service refuses with a back-off is sent again by the server while it keeps its turn. Set it for a service that limits an account's request rate, where a large clone otherwise fails with "Store overloaded, slow down". Uploads, metadata reads and DynamoDB are not affected. Unset, which is the default, there is no limit.
