-- Whether this Selu may notify phones at all is a setting of its own: it has
-- nothing to do with updates. It moves to `instance_meta` under `push_enabled`
-- ('1' or '0'), read through `notifications/settings.rs`.
INSERT OR REPLACE INTO instance_meta (key, value)
SELECT 'push_enabled', CASE WHEN COALESCE(push_notifications_enabled, 0) <> 0 THEN '1' ELSE '0' END
FROM system_update_settings WHERE id = 'global';

ALTER TABLE system_update_settings DROP COLUMN push_notifications_enabled;
