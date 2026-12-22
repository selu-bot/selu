-- Pictures from skills: whether a picture a skill's tool sends with its
-- result is given to the main model to look at.
--   auto  when the model is known to look at pictures (the default)
--   on    always, for a model that sees and is not known to Selu
--   off   never; the model works with the text a skill sends
ALTER TABLE default_model_config ADD COLUMN tool_pictures TEXT NOT NULL DEFAULT 'auto';
