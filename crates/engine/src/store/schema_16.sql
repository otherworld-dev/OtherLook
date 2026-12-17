-- Version 16: a designed signature keeps its design (JSON the UI owns) next to the HTML made
-- from it; NULL means a custom signature edited as HTML.
ALTER TABLE signatures ADD COLUMN design_json TEXT;
