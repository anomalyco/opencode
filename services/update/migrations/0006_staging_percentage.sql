ALTER TABLE channel_rollout ADD COLUMN staging_percentage INTEGER NOT NULL DEFAULT 100 CHECK (staging_percentage BETWEEN 0 AND 100);
