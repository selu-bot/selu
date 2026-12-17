-- M9: "Pico AI Server" becomes "a model on your own machine" — any server
-- that speaks the OpenAI chat API (Ollama, LM Studio, llama.cpp, Pico).

UPDATE llm_providers SET id = 'local', display_name = 'Model on your own machine' WHERE id = 'pico';
UPDATE default_model_config SET provider_id = 'local' WHERE provider_id = 'pico';
UPDATE default_image_model_config SET provider_id = 'local' WHERE provider_id = 'pico';
UPDATE llm_usage SET provider_id = 'local' WHERE provider_id = 'pico';
