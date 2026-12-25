# From an empty iPhone to the game

For somebody who does this for the first time. The pages of the app that are described here belong to the release app, whose source
is not on this branch; here are the PC's side and the format of the set. The app comes without the game's files: you bring your own copy, made
small enough for a phone on a computer. There are three steps:

1. **Make the game set** on the computer. Once, most of a day, almost all of it waiting.
2. **Bring it to the iPhone** with a drive, the cable or your own network. Minutes to an hour and a half.
3. **The app takes over:** it copies, checks every byte, gets the graphics ready and says what it is doing.

Only use a copy of the game that is yours, and keep the set for your own phone: it is made from your copy. The same goes
for the app's file (`.ipa`): it holds the game's program, translated for the iPhone, and pictures from the game. The game
has to be version **1.0.2.1**. The app is made for this one; the tool and the app both check it.

## What you need

| | |
|---|---|
| iPhone | iPhone 17 Pro Max with the app on it. That is the phone it was made and tried on. |
| Free room on the iPhone | about 119 GB: 115 GB for the game and 4 GB for what it writes while you play |
| Computer | Windows or Mac (tried on Windows only), with your copy of the game and about 240 GB free, half of it if the set goes straight to a drive |
| A way to the iPhone | a USB-C drive with 116 GB free (the fast way), or the cable that came with the phone (an hour or more) |

Look at the free room on the iPhone under Settings, General, iPhone Storage. The number there also counts what the
iPhone could clear by itself, such as photos that are kept in iCloud. In our measurements it never did that for the
game, so there should be clearly more than 119 GB. The app looks at what is really empty and says so before it copies.

**Using a drive?** It has to be formatted as **exFAT** (or APFS on a Mac): the older FAT32 cannot hold files this large,
and an iPhone cannot read NTFS. On Windows: right-click the drive, Format, exFAT. Formatting deletes everything that is on
the drive.

## Step 1: make the game set (computer, once)

The set is put together from three things: the game's archives made smaller (**packs**, 1a), the **graphics programs** for
the iPhone (1b), and your copy of the game. 1a and 1b still need somebody who knows this project. With a finished set,
go straight to step 2.

**On Windows, BareMetal VI Setup does the rest** (1c and step 2): it looks for the game, the packs, the graphics programs,
drives and the iPhone by itself, says what it found and what is missing, and brings the set to the iPhone, a drive or a
folder. It can be stopped and goes on where it was. Without it, the tools below do the same by hand. They need Python 3.9
or newer, free from [python.org](https://www.python.org/downloads/).

### 1a. The packs

The game is far too large for a phone as it is sold (about 224 GB), so every archive of it is made smaller once.
`tools/rebuild` makes the present packs again from the game, byte for byte; it takes a night. Its window (select the folder of the game,
press Start) is made to do the app in the same run, too. It needs a folder
of lists and tools that were made from the game and therefore are not in this repository: [tools/rebuild/README.md](../tools/rebuild/README.md)
says which, and how that folder is put together. `tools/gpk-pack` turns finished packs into the form an iPhone reads fastest.

You are done when you have a folder with 79 files that end in `.gpk`, and beside each of them a small one that ends in
`.gpk.done`. That small file means "this one is finished". Never make one by hand.

### 1b. The graphics programs

An iPhone cannot turn the game's graphics programs into its own form, only a computer can. Without them there is no
picture. If they are missing in a set, the app says so before it copies anything.

1. They are made by `crates/baremetal-metal/examples/prebake.rs` with Apple's Metal Shader Converter (free from Apple).
   They belong to one version of the app: after an update that says so, make them again.
2. They are more than 60,000 small files. Pack them into two:

   ```
   python tools/ios/pack_graphics.py <folder with PREBUILT> --translations <folder> --to graphics
   ```

### 1c. Put it together

The set is one folder with everything the iPhone needs and a list. With the list the app can tell whether every single
byte arrived.

1. Using a drive? Plug it into the computer.
2. Start `tools/ios/make_set.py`. On Windows a double-click will do. On a Mac open Terminal, type `python3` and a
   space, drag the file into the window and press Enter.
3. It asks four things. Drag each folder into the window and press Enter:
   - the folder with the packs,
   - the folder with your copy of the game (it is only read),
   - the folder `graphics` from 1b,
   - where the set goes: your drive, or any folder with enough room if you use the cable.
4. Wait until it says `Done`. If something is missing, not finished or of another version, it says what, and makes
   nothing by halves.

You now have a folder called **BareMetal VI game set**. Leave the names of the files in it as they are.

You can stop at any time (close the window or press Ctrl+C) and start again the same way: it goes on where it was.

## Step 2: bring it to the iPhone

Open the app and tap **Start setup**. It asks how to copy the files.

**From an older BareMetal app on this iPhone** (the files are here already: seconds, and no extra room)

1. Close both apps. In the Files app open On My iPhone, then **BareMetal**. If it is not listed, restart the iPhone once.
2. Tap the three dots, then Select, and choose the folders `bootpack`, `game`, `library-cache`, `translations`, `images` and
   `baremetal`. Tap the folder button at the bottom, choose **BareMetal VI** and tap Move.
   The folder `baremetal` holds your saves, so your progress comes along.
3. Open BareMetal VI. It finds the files by itself and checks them. Delete the older app only after that, when the game has
   started once.

**With the drive**

1. Plug the drive into the iPhone and choose **USB drive or folder**.
2. Tap **Choose folder**, pick the folder **BareMetal VI game set** and tap Open.
3. Leave the drive plugged in and the app open until it is done.

**With the cable**

1. Connect the iPhone to the computer and unlock it. In BareMetal VI Setup choose **iPhone**, close the app on the iPhone and
   leave the cable in until the computer says that it is done.
2. Open the app. It finds the files by itself, moves them to their places, which takes no extra room, and checks them.

By hand: on Windows open **Apple Devices** (free in the Microsoft Store), on a Mac open **Finder**. Choose your iPhone,
then **Files**, then **BareMetal VI**. Open the folder **BareMetal VI game set** on the computer, select all files in it
(Ctrl+A, on a Mac Cmd+A) and drag them onto **BareMetal VI**. Drag the files, not the folder. As soon as the last one has
arrived and the app is open, it goes on by itself.

**Over your own network** (no drive, no cable; slower): share the folder on the computer. On the iPhone open the Files
app, tap the three dots, then Connect to Server. After that it can be chosen under **USB drive or folder** like a drive.

## Step 3: the app takes over

1. **Copying and checking.** Every byte is compared with the list while it is copied. Only a file that is right in every
   part gets its name, so a half copied file can never be mistaken for a whole one.
2. **Getting the graphics ready.** Once per phone and iOS version. The iPhone gets warm.
3. **Play.** The first start takes longer than later ones.

You can tap Stop, close the app, or lose the drive in the middle. Open the app again and tap **Resume copy**: what
was copied stays, only the last few pieces come once more.

## How long it takes

| | 115 GB take | How we know |
|---|---|---|
| 1b, packing the graphics programs | 1 to 2 minutes | measured on a Windows PC: 85 seconds |
| 1c, putting the set together | from 5 minutes to an hour, whatever the drive can write | measured on a Windows PC: 28 GB read and listed in 47 seconds |
| Drive to iPhone | 4 minutes with a very fast drive, 20 minutes with one that reads 100 MB a second | worked out: the phone's storage writes 550 MB a second (measured) |
| Cable to iPhone | 60 to 85 minutes | measured on an iPhone 17 Pro Max: 23 to 32 MB a second |
| Checking everything later | one to five minutes | worked out: the phone's storage reads 1,580 MB a second (measured) |

## Later

- **Check the game files:** tap **Check now** (later **Check again**) on the page Game files. The app reads every byte
  again. Do this if something is missing, silent or strange in the game.
- **Repair:** if a file is damaged, the app names it. Connect the drive or the computer again and tap **Repair**. It takes
  only the damaged pieces from the set (64 MB each), so this is quick. **Change source** takes them from another drive or
  folder than the first time. Keep the set, or make it again.
- **What the game did last time:** if it closed by itself, ran out of memory, stopped at a file or stood still, the start
  screen says so and offers the check of the files or a report.
- **Your progress:** the app keeps copies of the saves, one at each start that finds them changed: the ten newest and
  all of the last day (`saves-kept`, beside `saves`).
- **A new version of the app:** install it over the old one. **Never delete the app to update it:** the game files and
  your saves would be deleted with it. The same goes for an older app that still holds the files: move them first, as
  under Step 2.
- **A new version of the game files:** make a new set and choose it like the first one. Only what is different is
  copied.

## If something does not work

| The app or the tool says | What to do |
|---|---|
| This iPhone needs ... more free space for the game | Settings, General, iPhone Storage: remove what you do not need, then Resume copy |
| This iPhone has only ... of free space and the game needs ... | The rest is only there if the iPhone clears something by itself. Better remove apps or videos first. You can also choose the folder again and try: the app stops before the iPhone is full, and nothing is lost |
| This iPhone needs ... more free space. What iOS could free up by itself does not count | The same in the middle of a copy: remove apps or videos, then Resume copy |
| There is no game set in this folder | Choose the folder **BareMetal VI game set**, the one with `set.json` in it |
| The file list (set.json) is missing | You chose the packs of 1a. Do 1c and choose the folder it makes |
| This game set was made from a different version of the game | The app only works with version 1.0.2.1. Look for an update of the app, or use that version |
| This game set contains no graphics programs, and this iPhone has none yet | Do 1b, then 1c again. It adds what was missing, the rest stays |
| The drive or folder is no longer there | Plug the drive in again, wait a moment, then Resume copy. Try without an adapter or hub |
| Damaged or missing in the chosen folder: ... | The set itself is not whole. Do 1c again, it writes only what is wrong, then Repair |
| The file list is damaged | Copy the set again |
| These files came without a list | They were brought by other means. You can play, but nothing can be checked. Do 1c and step 2 to change that: files that are right stay |
| The iPhone does not show the drive | It has to be exFAT or APFS with one single partition. Some large drives need more power than the iPhone gives: use a hub with its own power |
| `... has no pack yet`, `it is not finished` (tool) | 1a is not complete. Let the packing tool run to its end |
| `... is formatted as FAT32` (tool) | Format the drive as exFAT, see "What you need" |

To compare a set with its list on the computer:

```
python tools/ios/make_set.py --check "E:\BareMetal VI game set"
```

## For the curious

The set is a flat folder: `pack/story000/story000.rpf.gpk` of the game is called `pack+story000+story000.rpf.gpk` in it,
because over a cable a computer can only send files to an app, no folders. `set.json` names every file with its size and
its SHA-256, large files also in pieces of 64 MiB. The code is `crates/baremetal-setup` (the app's side) and
`tools/ios/make_set.py` (the computer's side).

Tried so far, on a Windows PC and with made-up game files: making a set, and the whole way through the app's own pages and
code, with a browser in the place of the iPhone: copying from a drive and over the cable,
stopping, killing, damaging, repairing, a full phone, wrong folders. Not yet tried on an iPhone: steps 2 and 3 with a
finished set, by any of the three ways.
