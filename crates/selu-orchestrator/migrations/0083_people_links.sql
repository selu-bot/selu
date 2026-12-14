-- Shared concepts: people filled by any provider, and what a device says
-- about where sound would come out.

-- Which person an item of a provider became. A provider that fills the
-- concept `person` gets no row per item in `context_items`; its items are
-- people, and this is the link between its own id for one and the person.
CREATE TABLE people_links (
  user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  source_id    TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
  external_id  TEXT NOT NULL,           -- the provider's own id for the item
  person_id    TEXT NOT NULL REFERENCES people(id) ON DELETE CASCADE,
  content_hash TEXT NOT NULL,           -- diff without parsing
  device_id    TEXT REFERENCES devices(id) ON DELETE SET NULL,   -- the device that shared it, if one did
  PRIMARY KEY (user_id, source_id, external_id)
);
CREATE INDEX idx_people_links_person ON people_links(person_id);

-- What a provider told about a person beyond the columns: {relations, dates}.
ALTER TABLE people ADD COLUMN details_json TEXT NOT NULL DEFAULT '{}';

-- Where sound would come out on a device right now:
-- speaker|receiver|headphones|bluetooth|car|airplay. No device names.
ALTER TABLE devices ADD COLUMN audio_route TEXT;
ALTER TABLE devices ADD COLUMN audio_route_at TEXT;
