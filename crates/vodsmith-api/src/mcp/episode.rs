//! The tools for the open episode's info: metadata, title, release date,
//! summary, transcript keywords, description defaults and the credit roll.

use axum::http::Method;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use super::{Parameters, VodsmithMcp};
use crate::credit_roll::{self, CreditRollParams};
use crate::episode::{self, SetEpisodeParams};
use crate::write::{self, SetMetadataParams};

#[tool_router(router = episode_router, vis = "pub(super)")]
impl VodsmithMcp {
    #[tool(
        description = "Refresh an outro's member credit roll from YouTube's \"Your members\" CSV export (`csv`: its path). It works on the open project, which should be the outro's project (`list_outros` says which outro is open; `vodsmith outro members <id> <csv>` does it for any outro). Members are grouped by tier (highest price first), alphabetical within a tier; the export is kept in the outro's `members/`. If the project has a credit roll, only that roll changes (its window, length and look stay; one undo step); otherwise a 30 s roll is added at the start on a free overlay track. The roll's frames are drawn first (a few seconds at 4K). Returns members per tier, the roll's height and speed and seconds per name, with a warning when names go by in under 4 s (then the roll should be longer, not the text smaller). Then `vodsmith outro render <id>` (CLI) makes the render the outro's current one, which the series linked to it use."
    )]
    async fn credit_roll_from_members(
        &self,
        Parameters(q): Parameters<CreditRollParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/credit_roll",
            q,
            credit_roll::credit_roll_op,
        )
        .await
    }

    #[tool(
        description = "How the project's member credit roll stands (null when it has none): members per tier (highest price first), the roll's height and speed in the project's pixels, seconds each name is on screen, and warnings; `outro` is the id of the outro whose project this is. Read-only.",
        annotations(read_only_hint = true)
    )]
    async fn credit_roll_status(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/credit_roll", Ok(()), |st, ()| {
            credit_roll::credit_roll_status_op(st)
        })
        .await
    }

    #[tool(
        description = "Set the YouTube draft fields: any of `title`, `description`, `tags` (replaces the list). Fields you leave out are unchanged."
    )]
    async fn set_metadata(&self, Parameters(q): Parameters<SetMetadataParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/set_metadata", q, write::set_metadata_op)
            .await
    }

    #[tool(
        description = "The project's series id and name, episode number, subtitle, current title, the title the series' pattern would generate and the default render file name.",
        annotations(read_only_hint = true)
    )]
    async fn get_episode(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/episode", Ok(()), |st, ()| {
            episode::get_episode_op(st)
        })
        .await
    }

    #[tool(
        description = "Set the project's `series` (id from the user's series list), `episode` number and/or `subtitle`. Fields you leave out are unchanged; an empty string (or episode 0) clears one. The title follows the series' title pattern only while it is empty or still the generated one. `series_logo` picks which of the series' logos (from 1) this episode's thumbnail and shorts use."
    )]
    async fn set_episode(&self, Parameters(q): Parameters<SetEpisodeParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/episode", q, episode::set_episode_op)
            .await
    }

    #[tool(
        description = "Set when the open video goes out: `date` as `YYYY-MM-DD` or `YYYY-MM-DD HH:MM` (empty clears it). Its Nox card's due date follows it. One undo step."
    )]
    async fn set_release_date(
        &self,
        Parameters(q): Parameters<episode::ReleaseDateParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/release_date",
            q,
            episode::set_release_date_op,
        )
        .await
    }

    #[tool(
        description = "Set the link to the open video's written guide (a full `https://` address, e.g. `https://example.com/guides/ep-1`). The YouTube description gets a `Written guide: <link>` line after its own text (left out when the description already holds the link); it is in get_episode. Empty clears it. One undo step."
    )]
    async fn set_guide_url(
        &self,
        Parameters(q): Parameters<episode::GuideUrlParams>,
    ) -> CallToolResult {
        self.exec(Method::POST, "/v1/guide_url", q, episode::set_guide_url_op)
            .await
    }

    #[tool(
        description = "Set the open video's summary: a few sentences on what happens, written from its transcript (read `transcript` first). It shows in the Episode panel and goes on the video's Nox card. `to_description: true` also puts it at the top of the YouTube description (an earlier summary there is replaced). Empty clears it. One undo step."
    )]
    async fn set_summary(
        &self,
        Parameters(q): Parameters<episode::SummaryParams>,
    ) -> CallToolResult {
        self.exec(Method::POST, "/v1/summary", q, episode::set_summary_op)
            .await
    }

    #[tool(
        description = "Offer title ideas for the open video in the Episode panel, written from its transcript (read `transcript` first): three to five, best first, short and specific to what happens (a fight, a place, a find), at most 100 characters. For an episode of a series give only the episode title (the subtitle, e.g. `Ogre`); the series' title pattern adds the series and number (see get_episode). The user picks one there; nothing changes the title until then. Empty clears them. One undo step."
    )]
    async fn suggest_titles(
        &self,
        Parameters(q): Parameters<episode::TitleOptionsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/title_options",
            q,
            episode::suggest_titles_op,
        )
        .await
    }

    #[tool(
        description = "Where the transcript keywords are said on the open episode's timeline: each hit with its time (`t`, exact `t_ns`/`end_ns`), the keyword and the words as said, plus a count per keyword. The keywords are the global list and the episode's series list (list_keywords), or `keywords` to look for others. Needs transcripts.",
        annotations(read_only_hint = true)
    )]
    async fn keyword_hits(
        &self,
        Parameters(q): Parameters<crate::keywords::KeywordHitsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/keyword_hits",
            q,
            crate::keywords::keyword_hits_op,
        )
        .await
    }

    #[tool(
        description = "Keywords worth listing for the open episode, from its transcript: names (capitalised mid-sentence) and words said unusually often, not already listed, with how often each is said. Add the good ones with set_keywords.",
        annotations(read_only_hint = true)
    )]
    async fn suggest_keywords(
        &self,
        Parameters(q): Parameters<crate::keywords::SuggestKeywordsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/suggest_keywords",
            q,
            crate::keywords::suggest_keywords_op,
        )
        .await
    }

    #[tool(
        description = "Add chapter markers on the open episode where keywords are said: the first time each keyword is said (or `every` time), at least `min_gap_secs` apart (default 60) and from existing chapters, named after the keyword. One undo step. `keywords` limits it to some."
    )]
    async fn keyword_chapters(
        &self,
        Parameters(q): Parameters<crate::keywords::KeywordChaptersParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/keyword_chapters",
            q,
            crate::keywords::keyword_chapters_op,
        )
        .await
    }

    #[tool(
        description = "The transcript keyword lists: the global one (every video) and each series' own (or one `series`). Keywords are tagged on the timeline where they are said and count as hot moments for shorts. Works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn list_keywords(
        &self,
        Parameters(q): Parameters<crate::keywords::ListKeywordsParams>,
    ) -> CallToolResult {
        self.library(q, crate::keywords::list_keywords_op).await
    }

    #[tool(
        description = "Change a transcript keyword list: `add` and/or `remove` words or phrases (any case) on the global list, or on `series`' own. Works with no episode open."
    )]
    async fn set_keywords(
        &self,
        Parameters(q): Parameters<crate::keywords::SetKeywordsParams>,
    ) -> CallToolResult {
        self.library(q, crate::keywords::set_keywords_op).await
    }

    #[tool(
        description = "The default descriptions: the global text and tags (`global`, every video) and each series' own (or one `series`). When a video is rendered or uploaded, its series' text (else the global one) is added under its own description, before the chapters, with the title pattern's placeholders filled ({series}, {ep}, {ep:0N}, {subtitle}, {game}); the series' and global tags are added to its own. `text: null` on a series means it uses the global text. Works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn description_defaults(
        &self,
        Parameters(q): Parameters<crate::description_defaults::ListDefaultsParams>,
    ) -> CallToolResult {
        self.library(q, crate::description_defaults::description_defaults_op)
            .await
    }

    #[tool(
        description = "Change a default description: the global one, or `series`' own. `text` replaces the standing text (playlist, members and social links; placeholders as in title patterns; empty clears it, and a series then uses the global text); `tags` replaces the default tag list (empty clears it). Fields left out are unchanged. This changes the user's settings or series library, not a project, and is not undoable; it applies to every video rendered or uploaded afterwards. Works with no episode open."
    )]
    async fn set_description_defaults(
        &self,
        Parameters(q): Parameters<crate::description_defaults::SetDefaultsParams>,
    ) -> CallToolResult {
        self.library(q, crate::description_defaults::set_description_defaults_op)
            .await
    }
}
