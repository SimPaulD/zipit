# Decisions and known gaps after stage 2a

What was decided while building the Windows app and its installer, beyond the [design](superpowers/specs/2026-12-23-zipit-design.md), and what each decision costs if it turns out wrong. The [list for stage 1](decisions-stage-1.md) covers the engine and the command line.

## What you may notice

| Decision | Why | Cost |
|---|---|---|
| "Replace" never swaps an archive for an incomplete one. If a file can't be read, the new archive becomes `name (2).zipit` and the window says so. The same goes for `--overwrite` | The file may exist nowhere but in the old archive. This changes a decision from stage 1 | Regular backups with a file that is always locked pile up numbered archives |
| If an archive's name is taken, the window offers "Keep both", "Replace" and "Cancel" | "Keep mine" makes no sense for an archive | None |
| Several selected archives are extracted one after another in one window. Cancel stops all of them, and finished ones stay | One window each would share the processor and the memory | None |
| If files exist already, the question comes for each of these archives | "Replace" for one archive must not silently count for the next | More clicks |
| After "Change", an archive goes into a new folder inside the chosen one, unless that one is empty or has the archive's name | Thousands of files could end up between others | "Extract here" does without the new folder |
| `notes.zipit` next to a file called `notes` is extracted to `notes (extracted)` | It couldn't be extracted with default names otherwise | None |
| A click on the drop area chooses files, and "Choose a folder" is a second button | Windows has no dialog for both | None |
| The window only extracts whole archives | Parts can be extracted with the command line's `--only` | A button can be added |
| Only the first click of a double click counts if the second one would hit something else | "Cancel" appears where "Pack" was | None |
| Files dropped on the window during work are ignored | Nothing is lost, and the work goes on | No message says so |
| Uninstalling keeps the theme unless "Delete the application data" is ticked | An update can run the old uninstaller | A file of 20 bytes stays |
| "Extract here" and "Extract to folder" stay in the menu even if another app opens `.zipit` files | They are useful either way | None |
| If files disappear while they are packed under a new name, the archive is kept without them, and the window lists them | What could be read is better than nothing | An incomplete archive has a normal name |
| If a drive disappears during extraction, zipit stops at once and says that the work isn't complete | It said before that everything was extracted | A `.zipit-part` may stay on the drive |
| Names that use text direction to look like another type are shown as they are | Explorer does the same | A disguised name isn't pointed out |

## How it is built

| Decision | Why | Cost |
|---|---|---|
| Rust keeps all paths and makes every sentence. The page only shows them and sends back choices | Nothing on the page can name another file, and it can be tested without a window | One more file than planned, `session.rs` |
| The page may load nothing from outside, and shortcuts like F5 and Ctrl+P are off | F5 would reset the page during work | None |
| Reading a folder only lists it. Its files are opened when packing starts | With 100,000 files, the first screen would wait for Windows Defender | None |
| The browser component is started by zipit itself, with everything off that connects by itself, crash reports included | It would contact Microsoft and a DNS service | Its crash reports stay in its cache until zipit is uninstalled |
| Settings that only the installer needs are in `tauri.release.conf.json` | Tests would need the finished programs otherwise | `cargo tauri build` needs `--config`; `scripts/build-release.ps1` does that |
| "Within 10% of the command line" is measured with long jobs | With short ones, opening the window takes longer than the work | None |
| Folders with 100,000 files are tested by hand | Making them takes longer than all other tests together | A slowdown would be noticed late |

## Known gaps

- Explorer hides "Pack with zipit" when more than 100 files are selected. Packing their folder works. The menu of Windows 11 (stage 4) has no such limit.
- If the browser component is missing or broken, zipit ends without a message. The installer repairs that.
- On very small work areas, such as 1366 × 768 at 175%, the window is larger than the screen. At 150% everything can be reached.
- If another program takes over `.zipit` files after zipit, uninstalling zipit gives them to the program from before zipit.
- `scripts/check-install.ps1` doesn't notice a zipit that is installed in another folder than the usual one.
- Not tried: dragging files from a file manager with a real mouse, and a real signature.
