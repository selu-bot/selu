-- Phones are rows in `devices` now (push token, bearer token hash,
-- notification key). The old per-user list of push tokens is not copied: a
-- device row needs a token hash and a key, so the app registers again.
DROP TABLE IF EXISTS mobile_device_tokens;
