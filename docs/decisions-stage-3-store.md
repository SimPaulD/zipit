# Decisions of stage 3: the Microsoft Store

What was decided while building the version for the Microsoft Store, beyond the [plan](superpowers/plans/2026-12-28-zipit-store-version.md), and what each decision costs if it turns out wrong.

| Decision | Why | If it is wrong |
|---|---|---|
| The types and their names in the package come from the installer's list when the package is built | Two lists would differ some day | None |
| Every entry of the menu exists, and those that don't fit hide themselves | Windows doesn't say what is selected when it asks for the list | None |
| To see which entries fit, the menu looks at the first 200 selected files | Explorer waits for the answer | With an archive for each of the first 200 and something else behind them, "Extract here" is offered, and zipit then says what it couldn't extract |
| The selected files reach the app in a file in the temporary folder, not on the command line | A command line holds about 32,000 letters | None |
| The menu's library stays loaded until Windows ends its process | Unloading too early would crash that process | A little memory for a short time |
| A missing WebView2 is said in a plain Windows message, in both versions | Before, zipit just didn't open | None |
| The menu is tested through the library's own entry point, and the finished library only inside the installed package on GitHub's machines | Cargo doesn't promise where the finished library is during tests | A mistake in how it is packed shows a little later |
| The package is made and tested with every release, but it is no download | Without the Store's signature, nobody could install it | None |

## Checked on GitHub's machines (Windows Server 2025)

- Microsoft's own check passes. Its optional part for Windows in S mode complains that zipit starts other programs, which it does to show a file in its app.
- All 24 types are offered under "Open with", none is reserved.
- A file viewed from an archive can be read by other programs.
- The package and the version from GitHub work beside each other, and uninstalling the package leaves the other one as it was.

## Known gaps

- Nobody has seen the menu in Windows 11's Explorer yet. The machines have a server version of Windows.
- With both versions installed, their entries appear twice.
- On Windows 10, the version from the Store can't fetch WebView2 itself. It says where to get it.
