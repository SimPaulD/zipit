# Privacy

zipit works on your PC and collects nothing.

- It never sends your files, their names, your passwords or anything about you anywhere, not to the author and not to anybody else.
- It has no accounts, no ads and no statistics, and it doesn't look for updates. The version from the Microsoft Store is updated by the Store, for which [Microsoft's privacy statement](https://privacy.microsoft.com/privacystatement) applies.
- It remembers two things on your PC: the colour theme you chose, and whether you answered the question about opening other archives. Uninstalling the version from the Microsoft Store deletes both. The installer from GitHub deletes them if you tick the box for it.
- To show a file from an archive in another app, it writes that file into Windows' temporary folder and deletes it afterwards.
- Its window is drawn by Microsoft Edge WebView2, a part of Windows. zipit starts it so that it can't connect to anything.

You can check all of this in the [source code](https://github.com/SimPaulD/zipit). Questions: [open an issue](https://github.com/SimPaulD/zipit/issues). Issues are public, so don't write anything private there.
