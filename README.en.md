# FilerMan

[Русский](README.md)

FilerMan is a fast two-pane file manager with tabs for Windows 10 and 11. It is written in Rust,
is a single file and needs no installation.

![Two panes, folder sizes](docs/dark.png)

## Features

- **Two panes and tabs:** copy and move files from one folder to another without a second window.
- **Folder sizes:** counted in the background; the bar under a size shows what takes the most space.
- **Preview with Space:** pictures, animated GIFs, video, music, PDF and text open over the list, the arrow keys go through the files.
- **Thumbnails:** Ctrl+2 shows the folder as tiles with pictures and video frames, Ctrl+1 brings the list back. Each pane has its own view.
- **Favorites:** the folders you need are always on the left. Add them with a right-click.
- **ZIP archives:** open like ordinary folders; you can preview and copy the files inside. Right-click to compress the selection into a new archive or to extract a whole one.
- **Disk map:** Ctrl+M shows a folder or a whole drive as rectangles: the more space something takes, the bigger its rectangle. You see at once what has eaten the space.
- **Who holds the file:** if a file cannot be deleted, FilerMan names the program that has it open and can ask that program to close.
- **Comparing folders:** Ctrl+D shows what is missing or newer in the folders of the two panes and copies the difference. It never deletes anything.
- **Identical files:** finds copies by content, not by name. Extra ones go to the Recycle Bin, and one file always stays.
- **Small helpers:** a new text file, a terminal in this folder, a SHA-256 checksum.
- **Many names at once:** select files and press F2. Add numbers or replace part of the name, and see the result first.
- **Windows menu:** commands of other programs such as 7-Zip, “Send to” and “Properties”. Opens from the usual menu or directly with Shift and right-click.
- **Instant updates:** changes in the open folder are visible at once, including new file sizes.
- **Drag and drop:** between panes, to folders and drives on the left, to other programs and from them. Files are moved within a drive and copied to another one; Ctrl always copies, Shift always moves.
- **Band selection:** drag with the left button from an empty spot, including the space to the right of a name. Ctrl adds to the selection, and the list scrolls at its edge.
- **Search:** start typing to search the folder, or press Ctrl+Shift+F to search the whole drive by name. Names are remembered, so further searches are almost instant. Ctrl+G searches for text inside files: plain text, Word, Excel, PowerPoint and LibreOffice.
- **Undo:** a new folder, copying, moving, renaming and deleting to the Recycle Bin can be undone.
- **Smoothness:** frames follow the monitor, at 60, 144 Hz and above.

Delete sends files to the Recycle Bin. Shift+Delete deletes permanently, and the program always asks first.
If there is no Recycle Bin, for example on a USB stick, it warns you and asks before deleting too.

The light or dark theme follows the Windows settings. The interface is in English and Russian: the
language is taken from Windows at first start, and a button in the bottom right corner switches it.

![Thumbnails](docs/tiles.png)

![Searching the whole drive](docs/search.png)

![Picture preview](docs/preview.png)

![Disk map](docs/map.png)

![Comparing folders](docs/compare.png)

<details>
<summary>Light theme</summary>

![Light theme](docs/light.png)

</details>

The files and drives in the pictures are made up, and the pictures show the Russian interface.

## Keys

| Keys | What they do |
|---|---|
| Space | preview the selected file |
| Page Up, Page Down, wheel | in a PDF preview: another page |
| P, M | in the preview: pause, mute |
| Shift+← →, Shift+↑ ↓ | in the preview: skip 5 seconds, volume |
| Enter, Backspace | open, up one level |
| Tab | the other pane |
| Ctrl+T, Ctrl+W, Ctrl+Tab | new tab, close it, next tab |
| Ctrl+C, Ctrl+X, Ctrl+V | copy, cut, paste |
| Ctrl+Shift+N, F2 | new folder, rename one file or many at once |
| Delete, Shift+Delete | to the Recycle Bin, delete permanently |
| Ctrl+Z | undo |
| Ctrl+D | compare the folders in the panes |
| Ctrl+M | map: what takes space |
| Ctrl+1, Ctrl+2 | list, thumbnails |
| Alt+Enter, Shift+F10 | properties, Windows menu |
| Ctrl+L | type a path |
| Ctrl+F, Ctrl+Shift+F, Ctrl+G | search the folder, the whole drive, inside files |
| Alt+← and Alt+→ | back and forward |
| Ctrl+H | show hidden files |
| F5 | refresh the list and sizes |

## Download

Ready-made programs are in the Releases section.

| File | For |
|---|---|
| `FilerMan-…-x64.zip` | ordinary 64-bit Windows 10 and 11, Windows 11 on ARM |
| `FilerMan-…-x86.zip` | 32-bit Windows 10 and Windows 10 on ARM |

Unpack the archive and start the program. It has no digital signature, so Windows may show a warning.
To continue, click “More info” → “Run anyway”.

All versions of Windows 10, from the very first one, and Windows 11 are supported. The program has been
tested on 64-bit Windows 10 22H2; it has not been run on other systems yet.

## Good to know

- The program does not go online by itself. Only when you click the version number in the settings (the gear at the top) does it ask GitHub for a newer one. Settings are stored in `%APPDATA%\filerman\settings.txt`.
- If the program closes because of an error, it says so and leaves the details in `%APPDATA%\filerman\crash.log`. They are not sent anywhere.
- If you shut the computer down while files are being copied, Windows shows that FilerMan is still working. It closes by itself when it is done.
- What Windows menu commands do, for example unpacking an archive, cannot be undone by the program.
- While a folder is open, other programs cannot rename the folder that contains it. FilerMan itself can.
- On USB sticks, external and network drives changes appear in about a second, and new file sizes after you return to the window or press F5: this way the drive can be removed safely.
- Replacing a file with another of the same name cannot be undone; the program tells you about it.
- “5 GB or more” as a folder size means that Windows did not let the program read some of the contents. Folder sizes are not counted on network drives.
- Folders can be opened here from Explorer: turn on “Open in FilerMan” in the settings. In Windows 11 the item is under “Show more options”. The program itself can also be started with a path: `FilerMan.exe "D:\Photos"`.
- The map shows space taken on the drive itself: files that are only in the cloud are not included. Some Windows folders are visible only to an administrator, and that space is marked separately.
- When comparing, files with the same size and date are considered identical. If the dates differ but the size is the same, the contents are compared.
- Identical files are not looked for in the folders of Windows and programs: the copies there are needed where they are. Hidden files count if they are shown (Ctrl+H).
- Existing archives are never changed, only new ones are created. Files with a password or a rare kind of compression cannot be extracted: use “Open in another program” in the menu for them. Other archives such as RAR and 7z only open in their own program.
- A file opened straight from an archive is a temporary read-only copy. It is deleted when FilerMan closes.
- Searching by name shows no more than 10,000 rows. Searching inside files reads all of them, so it takes long in a large folder. PDF and files over 32 MB are skipped.
- Hidden files are found if they are shown (Ctrl+H).
- The first search on a drive reads all names. On an SSD with a million files it took about 9 seconds, and matches appear at once. The names take up memory while the search is open and for 5 minutes after.
- If you run the program as administrator, names on NTFS drives are taken straight from the table of the drive. Do not do this without need: everything you do with files will have administrator rights too.
- The preview does not download files that are only in the cloud.
- Video and music are played by Windows itself, so the formats depend on the installed codecs. The “N” editions of Windows need the Media Feature Pack.
- PDF pages are drawn by Windows itself. There is no preview of Word documents yet.
- Which pictures open depends on Windows: HEIC and AVIF may need extensions from Microsoft Store.

## Building

You need Rust (a recent stable version) and the C++ build tools from Visual Studio Build Tools.

```powershell
cargo build --release
```

The tests do not open any windows. They create files only in the temporary folder, and some of them go through the Recycle Bin:

```powershell
cargo test
```

## Code signing policy

See [Code signing policy in English](README.md#подпись-программы-code-signing-policy).

## License

[MIT](LICENSE). The licenses of the libraries and fonts used are collected in [THIRD-PARTY.txt](THIRD-PARTY.txt).
