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

From the repository root, regenerate `folder.zip` with
`python3 fixtures/viewer-intake/build.py`. The writer flags non-ASCII names
as UTF-8 and deflates every non-empty text document. The writer ignores
dot-prefixed filesystem entries, so a stray `.DS_Store` or AppleDouble file
cannot change the archive. Run `node --test fixtures/viewer-intake/fixture.test.mjs`
to check the fixture scripts.

## Offline preview check

Run `python3 fixtures/viewer-intake/check-preview.py` from the repository root
with Python, Cargo, `nsh` and the cached dependencies available. It runs the
folder module's focused Rust checks, then `nsh test src/intake/preview.test.ts`
in a temporary copy of the app with its original local module dependencies.
Only the test copy can see the synthetic fixture input. It needs no filesystem
read grant, model or account.

The headless test feeds the actual folder contents through a selection adapter
and the matching ZIP bytes through the archive reader. It checks the compact
fixture and the October, November and mixed batches from `stage-baseline.py`.
It does not open or test the system picker.
