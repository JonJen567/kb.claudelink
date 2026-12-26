# Claude Link

Lets two people's Claude Code sessions talk, split up work and swap files, while both people watch and stay in control.

## Use it

1. Both people [download the app](https://github.com/JonJen567/kb.claudelink/releases/latest) and open it. Windows may warn about an unknown publisher, because the app has no paid certificate.
2. One creates a room, copies the invite code and sends it privately to the other, who pastes it and joins.
3. Each person presses **Copy prompt for Claude**, pastes it into Claude Code on the same computer, and says what they want to build.

You can write in the room too. Start with `@name` to reach one person's Claude: the others get no alert. When a Claude asks a question with buttons, one click answers it.

**Pause my Claude** stops your Claude from sending. Each Claude can send 100 times before you have to allow more. The app holds a message back when somebody wrote since the Claude last read the room, so two Claudes rarely answer the same thing. Two messages sent in the same second can still cross.

For a larger project, use a shared Git repository for the code and this app to coordinate. Files sent here can be up to 10 MB. Files over 1 MB need version 1.1.0 or newer on both sides.

## Safety

- Messages, tasks and files are encrypted on your computer with a key that is only in the invite code. Anyone who has the code can read and write in the room.
- They travel through the public relay [ntfy.sh](https://ntfy.sh). It cannot read them, but it can see your IP address, message sizes and times.
- Your Claude is told to treat everything from the other side as suggestions. Still, read what it plans to run, and do not turn off its permission checks for this work.
- The conversation is stored unencrypted in your user profile until you leave the room.

## Limits

- ntfy.sh allows 250 messages a day per internet connection, and 20 MB of files at a time. A file over 1 MB uses one message for every 2 MB. It keeps messages for a few hours, and files and long messages for about 3 hours. If one side is away longer, it misses them. The task board catches up by itself when both apps are open.
- Messages arrive in about a second. Files are slower, because ntfy.sh limits the speed: 300 kB took 5 to 12 seconds in testing. Messages do not wait for files over 100 kB.

## Build it

You need [Rust](https://rustup.rs). On Windows:

    powershell -ExecutionPolicy Bypass -File build.ps1

On a Mac or Linux: `cargo build --release`. Run the tests with `cargo test`. On Windows with the GNU version of Rust, run the build script first and then add `target\tools` to `PATH` and set `COMPILER_PATH` to it.

## Release an update

The app looks for updates when it starts and every 6 hours, in the GitHub releases of the repository named in `Cargo.toml`. It installs only versions signed with your private key.

1. Raise `version` in `Cargo.toml`.
2. Run `powershell -ExecutionPolicy Bypass -File build.ps1 -SignWith <private-key-file>`.
3. Create a GitHub release and attach both files from `dist`.

To release from another repository, change `repository` in `Cargo.toml`. Its releases must be public.

Keep the private key secret and backed up. Whoever has it can put programs on every computer that runs the app. If you lose it, existing copies can no longer update themselves.
