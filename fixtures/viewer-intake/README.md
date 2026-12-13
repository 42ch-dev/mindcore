# Viewer intake fixtures

Two containers holding the same twelve entries, for the preview acceptance case
V2: pick `folder/` with the folder button, then `folder.zip` with the ZIP
button. Both answer seven documents and five excluded items.

Documents: `10-21 观测记录.md`, `10-21 值班记录.md` (CRLF), `10-22 站务会议.md`,
`10-22 天气通报.md`, `10-23 图书清单.md`, `10-23 食堂菜单.md`,
`10-24 设备手册.txt`.

Excluded: `10-25 巡检报告.pdf`, `10-26 站区照片.jpg` and `10-27 口述录音.m4a`
(not text), `10-28 未记录.md` (empty) and `Thumbs.db` (system; `.DS_Store` is
outside version control by the reader's own global ignore).

`folder.zip` is written from `folder/` by `python3 fixtures/viewer-intake/build.py`,
so it is reproducible and nothing was extracted or renamed. The archive carries
every name below its root, sets general-purpose bit 11 (UTF-8 name) on both header
copies of every non-ASCII entry, and deflates the non-empty text documents, so the
preview path really inflates a member. A fixed timestamp keeps two builds of the
same contents byte-identical (SHA-256
`8f8d2f5703d1e9bd6b3f371c02c61163a61c4e0601e600f71cc37f8b5423d310`).
