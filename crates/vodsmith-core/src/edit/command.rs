//! [`EditCommand`]: every change to a project, as a serializable value.

use serde::{Deserialize, Serialize};

use crate::model::{
    Asset, AssetId, AudioRole, Author, CaptionStyle, Clip, ClipId, CropKey, CutId, Effect,
    EffectId, EffectOwner, EffectParam, EffectParams, Key, LogAttachment, LogId, Marker, MarkerId,
    MarkerKind, NewSuggestedCut, OverlayKey, OverlayPlace, ProxyCodec, RecordedStart, ShortId,
    SuggestedCut, TitleStyle, Track, TrackId, TrackKind, Transition, TransitionId, TransitionKind,
};
use crate::time::{FrameRate, Ns, Range};

/// Which end of a clip a trim moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    In,
    Out,
}

/// What `EditShort` does to a short's captions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptionsEdit {
    /// Burn captions in with this style.
    Set(CaptionStyle),
    /// No captions.
    Off,
}

/// A change to the project. Serializes as `{"op": "insert_clips", ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EditCommand {
    AddAsset {
        asset: Asset,
    },
    /// Sets an asset's durable identity: content key and recording
    /// start, both exactly as given. Never replaces a stored value with a
    /// different one.
    SetAssetIdentity {
        id: AssetId,
        content_key: Option<String>,
        recorded_start: Option<RecordedStart>,
        /// File size in bytes; `None` in older command journals.
        #[serde(default)]
        size: Option<u64>,
    },
    /// Points an asset at another file. Changes only `path`; the
    /// cache key, content key and recording start stay. The caller checks
    /// that the file is the same recording (`vodsmith_media::relink`).
    RelinkAsset {
        asset: AssetId,
        path: std::path::PathBuf,
    },
    /// Changes the role of some of an asset's audio streams, as
    /// `(stream index, role)`; the other streams keep theirs. Clips stay on
    /// their tracks. Rejects an unknown or repeated stream and a change that
    /// changes nothing.
    SetAssetRoles {
        asset: AssetId,
        roles: Vec<(u32, AudioRole)>,
    },
    /// Fails if clips still use the asset.
    RemoveAsset {
        id: AssetId,
    },
    /// Adds clips; fails on overlap or invalid clips. Clips carry their own
    /// ids (allocate with `Project::alloc_id` or let a command do it).
    InsertClips {
        clips: Vec<Clip>,
    },
    RemoveClips {
        ids: Vec<ClipId>,
    },
    /// Low-level primitive used as the inverse of complex edits: remove
    /// `remove`, then insert `insert` (exact clip values). Inserted clips may
    /// reuse removed ids.
    ReplaceClips {
        remove: Vec<ClipId>,
        insert: Vec<Clip>,
    },
    /// Same pattern as `ReplaceClips`, for markers (the inverse of ripple
    /// edits that move or delete markers).
    ReplaceMarkers {
        remove: Vec<MarkerId>,
        insert: Vec<Marker>,
    },
    /// Applies commands in order; all or nothing. The inverse is the reversed
    /// list of inverses. Transitions are cleaned up once, after the last
    /// command (see `edit::transitions`).
    Batch {
        commands: Vec<EditCommand>,
    },
    /// Cuts every clip under `at` in two (see `edit::split`). `clips: None`
    /// means every clip on every track.
    Split {
        at: Ns,
        clips: Option<Vec<ClipId>>,
    },
    /// Moves one edge of a clip and its linked clips to `to` (see
    /// `edit::trim`).
    Trim {
        clip: ClipId,
        edge: Edge,
        to: Ns,
        ripple: bool,
    },
    /// Moves clips by `delta`, overwriting what they land on (see
    /// `edit::moves`).
    MoveClips {
        ids: Vec<ClipId>,
        delta: Ns,
        to_track: Option<TrackId>,
    },
    /// Removes `range` from all tracks and closes the gap (see `edit::delete`).
    RippleDelete {
        range: Range,
    },
    /// Ripple delete of the timeline span of these clips.
    RippleDeleteClips {
        ids: Vec<ClipId>,
    },
    /// Removes clips and their linked clips, leaving a gap.
    Lift {
        ids: Vec<ClipId>,
    },
    /// Shifts the source window of a clip and its linked clips.
    Slip {
        clip: ClipId,
        delta: Ns,
    },
    /// Copies clips with overwrite (see `edit::slip`).
    Duplicate {
        ids: Vec<ClipId>,
        at: Option<Ns>,
    },
    /// Adds a track at `index` (`None` = at the bottom). Audio tracks may
    /// carry a role. Starts unmuted at unity gain.
    AddTrack {
        kind: TrackKind,
        name: String,
        role: Option<AudioRole>,
        index: Option<usize>,
    },
    /// Low-level primitive, the inverse of `RemoveTrack`: puts this exact
    /// track (id included) back at `index`.
    RestoreTrack {
        track: Track,
        index: usize,
    },
    /// Only works on an empty track; the error lists the clips otherwise.
    RemoveTrack {
        id: TrackId,
    },
    RenameTrack {
        id: TrackId,
        name: String,
    },
    /// Moves a track to position `index` in the top-to-bottom order.
    MoveTrack {
        id: TrackId,
        index: usize,
    },
    /// Sets the given fields; `gain` is linear, 0.0 to 4.0 (+12 dB).
    SetTrackMix {
        id: TrackId,
        muted: Option<bool>,
        solo: Option<bool>,
        gain: Option<f64>,
    },
    /// Sets gain (linear, 0.0 to 4.0) and fades of audio clips; `None`
    /// leaves a field alone. Fades are snapped and clamped to fit (see
    /// `edit::audio`). Linked clips are not included.
    SetClipAudio {
        ids: Vec<ClipId>,
        gain: Option<f64>,
        fade_in: Option<Ns>,
        fade_out: Option<Ns>,
    },
    /// Sets fades of video and overlay clips; `None` leaves a
    /// field alone. Snapped to frames and clamped to the clip like the audio
    /// fades. Audio clips are refused. Linked clips are not included.
    SetClipFades {
        clips: Vec<ClipId>,
        fade_in: Option<Ns>,
        fade_out: Option<Ns>,
    },
    /// Adds a transition at the cut between two adjacent clips of a video
    /// track (see `edit::transitions`). `duration` is snapped to frames and
    /// clamped to what the clips and handles allow, with a note.
    AddTransition {
        track: TrackId,
        left: ClipId,
        right: ClipId,
        kind: TransitionKind,
        duration: Ns,
    },
    /// Changes the kind and/or duration of a transition; `None` leaves a
    /// field alone.
    SetTransition {
        id: TransitionId,
        kind: Option<TransitionKind>,
        duration: Option<Ns>,
    },
    RemoveTransition {
        id: TransitionId,
    },
    /// Low-level primitive, the inverse of the transition commands and of the
    /// automatic clean-up after other edits: remove `remove`, then insert
    /// `insert` (exact values, not checked for validity).
    ReplaceTransitions {
        remove: Vec<TransitionId>,
        insert: Vec<Transition>,
    },
    /// Adds a short cut from the timeline (see `edit::shorts`).
    /// `range` is snapped to frames, must lie inside the timeline and be at
    /// most `max_len` long (`None`: 60 s). The author is recorded.
    AddShort {
        name: String,
        range: Range,
        #[serde(default)]
        captions: Option<CaptionStyle>,
        #[serde(default)]
        max_len: Option<Ns>,
    },
    /// Changes the name, range and/or captions of a short; `None` leaves a
    /// field alone. `max_len` is checked when `range` is set. Crop keys that
    /// fall after a shorter range are dropped.
    EditShort {
        id: ShortId,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        range: Option<Range>,
        #[serde(default)]
        captions: Option<CaptionsEdit>,
        #[serde(default)]
        max_len: Option<Ns>,
        /// Leave the episode's titles out of the render.
        #[serde(default)]
        hide_titles: Option<bool>,
    },
    /// Replaces all crop keys of a short (unsorted is fine, `x` is clamped
    /// to the frame with a note; an empty list centres the window).
    SetCropKeys {
        id: ShortId,
        keys: Vec<CropKey>,
    },
    RemoveShort {
        id: ShortId,
    },
    /// Low-level primitive, the inverse of the short commands and of the
    /// automatic clean-up after other edits: remove `remove`, then insert
    /// `insert` (exact values, not checked for validity).
    ReplaceShorts {
        remove: Vec<ShortId>,
        insert: Vec<crate::model::Short>,
    },
    /// Adds an effect to a clip or a track (see `edit::effects`).
    /// `params` carries the kind; `index` is the position among the owner's
    /// effects (`None`: last). The new effect is enabled and has no keys.
    AddEffect {
        owner: EffectOwner,
        params: EffectParams,
        #[serde(default)]
        index: Option<usize>,
    },
    /// Changes whether an effect is on and/or its static parameters; `None`
    /// leaves a field alone. `params` must be of the effect's own kind.
    EditEffect {
        id: EffectId,
        #[serde(default)]
        enabled: Option<bool>,
        #[serde(default)]
        params: Option<EffectParams>,
    },
    /// Replaces the keys of one parameter of an effect (unsorted is fine, an
    /// empty list removes the animation). Times are relative to the owner.
    SetEffectKeys {
        id: EffectId,
        param: EffectParam,
        keys: Vec<Key>,
    },
    RemoveEffect {
        id: EffectId,
    },
    /// Moves an effect to position `index` among its owner's effects.
    MoveEffect {
        id: EffectId,
        index: usize,
    },
    /// Low-level primitive, the inverse of the effect commands and of the
    /// automatic clean-up after other edits: replaces the whole effect list
    /// with exactly this (not checked for validity).
    ReplaceEffects {
        effects: Vec<Effect>,
    },
    /// Stores the mic's speech of one recording (source-time spans; empty
    /// removes it). Derived analysis that `Duck` effects follow: their keys
    /// are regenerated by the same command.
    SetSpeech {
        asset: AssetId,
        stream: u32,
        spans: Vec<Range>,
    },
    /// Stores the game's voice-over of one recording (source-time spans of
    /// its game stream; empty removes it). Derived analysis that `Boost`
    /// effects follow: their keys are regenerated by the same command.
    /// `spans` leave out where the mic talks; `full` is every line (empty:
    /// the same as `spans`), for a boost over the mic and a duck under it.
    SetVoiceOver {
        asset: AssetId,
        stream: u32,
        spans: Vec<Range>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        full: Vec<Range>,
    },
    /// Turns a `Duck` (or `Boost`) effect into a `Gain` effect with the
    /// envelope as its keys, for hand fixes.
    BakeDuck {
        id: EffectId,
    },
    /// Zooms a clip in around `(cx, cy)` (fractions of the frame) from the
    /// timeline time `at` for `duration`, easing in and out: the keys of a
    /// punch-in on the clip's `Zoom` effect, which is created if the clip has
    /// none. `scale` is above 1, up to 4. One
    /// undo step.
    PunchIn {
        clip: ClipId,
        at: Ns,
        duration: Ns,
        scale: f64,
        cx: f64,
        cy: f64,
    },
    /// Sets the constant speed of clips and their linked partners (see
    /// `edit::speed`). The source each clip
    /// plays stays the same, so the timeline length becomes source / speed
    /// and the clips after it ripple, like a ripple trim. `audio` says what
    /// a sped-up clip does with its sound.
    SetClipSpeed {
        clips: Vec<ClipId>,
        speed: crate::time::Speed,
        #[serde(default)]
        audio: crate::model::SpeedAudio,
    },
    /// A J cut: the linked audio clip starts
    /// `lead` before the clip it is linked with (negative: after). Absolute,
    /// so 0 undoes it. The audio before it on its track is trimmed.
    SetAudioLead {
        clip: ClipId,
        lead: Ns,
    },
    /// An L cut: the linked audio clip ends `tail` after its group (negative:
    /// before). The audio after it on its track is trimmed.
    SetAudioTail {
        clip: ClipId,
        tail: Ns,
    },
    AddMarker {
        at: Ns,
        name: String,
        kind: MarkerKind,
    },
    RenameMarker {
        id: MarkerId,
        name: String,
    },
    MoveMarker {
        id: MarkerId,
        to: Ns,
    },
    DeleteMarker {
        id: MarkerId,
    },
    SetMarkerKind {
        id: MarkerId,
        kind: MarkerKind,
    },
    /// Adds suggestions as `Pending`; the author is the executor's author.
    /// Nothing happens to the timeline.
    ProposeCuts {
        cuts: Vec<NewSuggestedCut>,
    },
    /// Ripple-deletes what the cuts cover (overlapping or touching cuts are
    /// merged first) and marks them accepted. Stale cuts are skipped with a
    /// note. See `edit::cuts`.
    AcceptCuts {
        ids: Vec<CutId>,
    },
    /// Marks pending cuts rejected; they stay so they are not proposed again.
    RejectCuts {
        ids: Vec<CutId>,
    },
    /// Keeps pending (or rejected) cuts as the game's voice-over
    /// (`CutStatus::VoiceOver`): nothing is deleted, and their range is
    /// boosted and ducked under like found voice-over. See `edit::cuts`.
    KeepAsVoiceOver {
        ids: Vec<CutId>,
    },
    /// Removes pending cuts (of one author, or all) before regenerating.
    ClearPendingCuts {
        author: Option<Author>,
    },
    /// Low-level primitive, the inverse of the cut commands: remove `remove`,
    /// then insert `insert` (exact values).
    ReplaceCuts {
        remove: Vec<CutId>,
        insert: Vec<SuggestedCut>,
    },
    /// Puts clips in one new link group.
    Link {
        ids: Vec<ClipId>,
    },
    /// Takes clips out of their link groups.
    Unlink {
        ids: Vec<ClipId>,
    },
    /// Attaches a game log to assets. `offset` is the clock skew
    /// correction, see [`LogAttachment`].
    AttachLog {
        path: std::path::PathBuf,
        parser_id: String,
        character: Option<String>,
        offset: Ns,
        applies_to: Vec<AssetId>,
    },
    SetLogOffset {
        id: LogId,
        offset: Ns,
    },
    DetachLog {
        id: LogId,
    },
    /// Low-level primitive, the inverse of `DetachLog` (and the resolved
    /// form of `AttachLog` for redo): puts this exact attachment back.
    RestoreLog {
        log: LogAttachment,
    },
    /// Adds a title clip on an overlay track. `range` is rounded to
    /// whole frames.
    AddTitle {
        track: TrackId,
        range: Range,
        text: String,
        style: TitleStyle,
    },
    /// Changes the text and/or style of a title; `None` leaves a field alone.
    EditTitle {
        clip: ClipId,
        text: Option<String>,
        style: Option<TitleStyle>,
    },
    /// Adds an image overlay clip on an overlay track. `range` is
    /// rounded to whole frames; `keys` (relative to the clip) animate the
    /// position.
    AddOverlay {
        track: TrackId,
        range: Range,
        image: String,
        place: OverlayPlace,
        keys: Vec<OverlayKey>,
    },
    /// Changes the image, place and/or position keys of an image overlay;
    /// `None` leaves a field alone. A text overlay's image changes only
    /// through `EditText`.
    EditOverlay {
        clip: ClipId,
        image: Option<String>,
        place: Option<OverlayPlace>,
        keys: Option<Vec<OverlayKey>>,
    },
    /// Adds a styled text overlay: `text` drawn to `image` (a PNG
    /// the caller rendered from it), the full frame width, its top at `y`
    /// (a fraction of the frame height). `range` is rounded to whole frames.
    AddText {
        track: TrackId,
        range: Range,
        text: crate::textblock::TextBlock,
        image: String,
        y: f64,
    },
    /// Replaces a text overlay's block and the PNG drawn from it.
    EditText {
        clip: ClipId,
        text: crate::textblock::TextBlock,
        image: String,
    },
    /// Adds a credit roll: `roll` drawn to the frame sequence
    /// `image` (`…/%05d.png`, made by the caller), across the frame with its
    /// top at the roll's window. `range` is rounded to whole frames.
    AddRoll {
        track: TrackId,
        range: Range,
        roll: crate::textblock::Roll,
        image: String,
    },
    /// Replaces a credit roll and its frame sequence.
    EditRoll {
        clip: ClipId,
        roll: crate::textblock::Roll,
        image: String,
    },
    /// Sets the YouTube draft fields; `None` leaves a field alone.
    SetMetadata {
        title: Option<String>,
        description: Option<String>,
        tags: Option<Vec<String>>,
    },
    /// Changes the project fps and/or size; `None` leaves a field alone.
    /// A new fps is only allowed while the timeline has no clips or markers
    /// (see `edit::settings`). `explicit` is what the project's
    /// `settings.explicit` becomes: `None` means `true` (the user chose);
    /// ingest passes `Some(false)` when it adopts the first recording.
    SetProjectSettings {
        fps: Option<FrameRate>,
        width: Option<u32>,
        height: Option<u32>,
        explicit: Option<bool>,
        /// The codec of the proxies built from now on; `None`
        /// leaves it alone. Does not count as the user choosing fps/size.
        #[serde(default)]
        proxy_codec: Option<ProxyCodec>,
    },
    /// Sets when the video goes out: `YYYY-MM-DD` or
    /// `YYYY-MM-DD HH:MM`; `None` clears it.
    SetReleaseDate {
        date: Option<String>,
    },
    /// Sets which of the series' logos the episode uses, from 1 (1 or
    /// `None`: the series logo).
    SetSeriesLogo {
        number: Option<u32>,
    },
    /// Sets the link to the video's written guide (an http(s) URL); `None`
    /// clears it.
    SetGuideUrl {
        url: Option<String>,
    },
    /// Sets the YouTube channel (its id in the channel list) the video
    /// uploads to instead of its series' or the default one; `None` clears
    /// it.
    SetYoutubeChannel {
        channel: Option<String>,
    },
    /// Sets the video's summary; `None` clears it.
    SetSummary {
        text: Option<String>,
    },
    /// Sets the title ideas offered in the Episode panel; empty
    /// clears them.
    SetTitleOptions {
        options: Vec<String>,
    },
    /// Sets the project's own font; `None` goes back to the app's
    /// default font.
    SetProjectFont {
        font: Option<String>,
    },
    /// Sets the project's series id, episode number and subtitle.
    /// All three are replaced; `None` clears a field. The title pattern is
    /// applied by the caller with a separate `SetMetadata`.
    SetEpisode {
        series: Option<String>,
        episode: Option<u32>,
        subtitle: Option<String>,
    },
    /// Records which clips are the series intro and outro, and the transition
    /// to add next to footage placed later (see `edit::bookends`).
    /// Replaces all three values.
    SetBookends {
        intro: Vec<ClipId>,
        outro: Vec<ClipId>,
        #[serde(default)]
        transition: Option<crate::model::BookendTransition>,
    },
    /// Opens a gap of `len` at `at`, moving later clips and markers right.
    InsertGap {
        at: Ns,
        len: Ns,
    },
}

impl EditCommand {
    /// Whether applying it can change what a render of the timeline shows
    /// or plays. False only for the episode's metadata, markers, shorts,
    /// game logs and cut suggestions (none of them reach the video);
    /// anything else counts, to be safe.
    pub fn changes_render(&self) -> bool {
        use EditCommand as E;
        match self {
            E::Batch { commands } => commands.iter().any(EditCommand::changes_render),
            E::SetMetadata { .. }
            | E::SetReleaseDate { .. }
            | E::SetSeriesLogo { .. }
            | E::SetGuideUrl { .. }
            | E::SetYoutubeChannel { .. }
            | E::SetSummary { .. }
            | E::SetEpisode { .. }
            | E::AddShort { .. }
            | E::EditShort { .. }
            | E::SetCropKeys { .. }
            | E::RemoveShort { .. }
            | E::ReplaceShorts { .. }
            | E::AddMarker { .. }
            | E::RenameMarker { .. }
            | E::MoveMarker { .. }
            | E::DeleteMarker { .. }
            | E::SetMarkerKind { .. }
            | E::ReplaceMarkers { .. }
            | E::ProposeCuts { .. }
            | E::RejectCuts { .. }
            | E::ClearPendingCuts { .. }
            | E::ReplaceCuts { .. }
            | E::AttachLog { .. }
            | E::SetLogOffset { .. }
            | E::DetachLog { .. }
            | E::RestoreLog { .. } => false,
            _ => true,
        }
    }
}
