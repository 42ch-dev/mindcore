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

`folder.zip` was written from `folder/` with `zip -X -r -q ../folder.zip .`, so
its names are UTF-8 bytes below the archive root and nothing was extracted or
renamed.
