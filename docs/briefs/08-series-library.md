# 08 – Series library

Written 2026-10-23. It extends brief 01 ("Data on disk") and replaces an
earlier flat `~/.config/vodsmith/series.json` series store.

## Model
A **series** is the top-level thing a creator works in, like a YouTube
series ("My Adventures in Norrath", "Season 2: Hardcore"). It has a
title, a game, a thumbnail template, a series logo and a game logo. Each
**episode** is one video and is exactly the project from brief 01 (one
`project.vodsmith.json`, its own cache, proxies, journal and exports), with
the series id and episode number in its metadata. Projects that
belong to no series ("loose" projects) keep working.

## Data on disk
```
<library>/                       default ~/Videos/VODsmith, set in user settings
  <series_id>/
    series.vodsmith.json          series record (title, game, counters, logos)
    logos/series.<ext>           copied in when attached
    logos/game.<ext>
    episodes/
      ep035/                     a normal project directory (brief 01)
        project.vodsmith.json
        .vodsmith/...
        thumbnails/              chosen frames, ep .kra and JPG
```
- The series record is user data, not a project: plain atomic writes, no
  `EditCommand`, no undo. Episode changes still go through `EditCommand`s.
- An episode finds its series by walking up to `series.vodsmith.json`, so a
  whole series folder can be moved or copied.
- On first start the old `series.json` is imported into series
  folders, then renamed `series.json.imported`.

## Media that moves
Creators often move raw recordings and published videos to a NAS, and
delete them after a while. An episode must survive its media moving or going
away:
- **Identity, not path.** An asset's identity is the content key taken when
  it was added (size + blake3 of head, middle and tail; Q15 without the
  mtime). The key is never recomputed from a new path, so proxies, waveforms,
  transcripts and log events stay valid after a move.
- **Recording start is stored.** The anchor (brief 03: OBS name,
  creation time or mtime − duration) is computed once at add time and saved
  with the asset, because a copy resets the mtime.
- **Offline media.** A missing original marks the asset offline. The episode
  still opens, plays and edits from its proxies. Only render, proxy rebuild
  and analysis that need the original are blocked, with a message naming the
  files.
- **Relink.** The user points at one file; VODsmith searches that folder and
  the configured media folders (e.g. `/path/to/recordings`, a NAS mount) for the
  others by name, then size, then content key. A relink is an `EditCommand`
  (undoable). A file whose content key does not match is refused unless
  forced.

## Start screen
A gallery like Krita's "Recent Images": a grid of 16:9 cards.
- **Library view:** one card per series, newest activity first. The image is
  the cover of the series' most recently edited episode, with the latest
  episode number as a badge and the series name below. "New series" card,
  "Open project…" and a row of recent loose projects.
- **Series view:** the series logo, name, game and settings, then one card
  per episode, newest first: cover, `#35 subtitle`, last edited and a media
  status dot (online, offline with proxies, offline without proxies).
  "New episode #36" creates the next episode folder and opens it.
- **Cover image** of an episode, first that exists: the exported thumbnail
  JPG, then `.vodsmith/cover.jpg` (a small frame VODsmith saves from
  the proxy at the playhead when the episode is saved), then the series logo,
  then a placeholder.
- Images load off the UI thread and are cached as textures. Every card has
  an accessible label.

## Not in scope
- Freeing proxies of published episodes to save space, and the one-year
  cleanup. They are later tickets.
- YouTube playlists.
