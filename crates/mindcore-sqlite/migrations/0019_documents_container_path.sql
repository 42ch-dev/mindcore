-- The container page's candidate range is a `(collection, path)` index range over the requested
-- container's subtree, not a scan of every document in the collection. The direct-child predicate
-- still filters descendants inside that range, and the `(path, entry_id)` keyset uses the same
-- index order.
CREATE INDEX documents_container_path ON documents (collection, path, entry_id);
