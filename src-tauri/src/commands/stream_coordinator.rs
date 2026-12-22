use super::language::{
    bracketed_language_tags, canonicalize_language_token, canonicalize_language_value,
    flag_language_tags,
};
use super::normalize_token_text;
use super::streaming_helpers::{normalize_source_id, stream_resolution_priority};
use crate::providers::addons::{
    language_mention_is_audio, stream_episode_match_texts, stream_year_match, AddonStream,
    SelectionPriority, StreamEpisodeMatch, StreamEpisodeMatchKind, StreamFlags,
    StreamMatchBadgeKind, StreamMatchSummary, StreamMatchTier, StreamRecommendationReason,
    StreamYearMatch,
};
use std::collections::{HashMap, HashSet};

/// "No recorded outcome" health priority; shared by the fetcher cooldown gate and the resume donor scan.
pub(crate) const DEFAULT_SOURCE_HEALTH_PRIORITY: u8 = 2;
pub(crate) const DEFAULT_STREAM_FAMILY_PRIORITY: u8 = 2;

#[derive(Clone, Copy)]
pub(crate) struct StreamMatchContext<'a> {
    pub media_type: &'a str,
    pub title: Option<&'a str>,
    pub accepted_years: &'a [u16],
    pub episode_targets: &'a [(u32, u32)],
    pub canonical_season: Option<u32>,
    /// True when the requested season is the show's final season — lets the episode
    /// battery resolve numberless "final season" naming claims (`SeasonClaims::matches`).
    pub is_final_season: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct StreamRecommendationInputs<'a> {
    pub resolve_only: bool,
    pub addon_source_priorities: &'a HashMap<String, u32>,
    pub source_health_priorities: &'a HashMap<String, u8>,
    pub stream_family_priorities: &'a HashMap<String, u8>,
    /// The preferred addon instance for this title scope — last source that succeeded recently, normalized.
    pub preferred_title_source_id: Option<&'a str>,
    pub match_context: StreamMatchContext<'a>,
    pub preferred_audio_language: Option<&'a str>,
    pub preferred_subtitle_language: Option<&'a str>,
}

/// Sort key computed once per stream so the comparator is a bare tuple compare.
/// Field order is rank order. Viability outranks reputation and preference:
/// a stream the player cannot load must never win.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct StreamRecommendationKey {
    pub episode_match: StreamEpisodeMatchKind,
    /// Same-tier split from `StreamEpisodeMatch`: an explicit season claim outranks
    /// an assumed one — a titled final-season release can't lose/win an Exact tie
    /// against a same-numbered file of the wrong season.
    pub season_claim_verified: bool,
    pub year_conflict: std::cmp::Reverse<bool>,
    pub title_match: i8,
    pub viability: u8,
    /// Audio named only in other languages ranks below untagged releases; `Reverse` = descending sort.
    pub audio_language_conflict: std::cmp::Reverse<bool>,
    pub language: u8,
    pub health: u8,
    pub family: u8,
    pub title_source_affinity: u8,
    pub quality: i32,
    pub year_verified: bool,
    pub language_bonus: u8,
    pub source_priority: u32,
    /// Oversize demotion before swarm stats so a bloated remux can't resurface on a tie; `Reverse` = descending sort.
    pub oversize: std::cmp::Reverse<bool>,
    pub seeders: u32,
    pub size_bytes: u64,
}

impl StreamRecommendationKey {
    pub(super) fn sort_key(self, playable: bool) -> (bool, std::cmp::Reverse<Self>) {
        (!playable, std::cmp::Reverse(self))
    }
}

#[derive(Clone, Copy)]
enum CanonicalSubtitlePref {
    Off,
    Lang(&'static str),
}

#[derive(Clone, Copy)]
struct CanonicalLanguagePrefs {
    audio: Option<&'static str>,
    subtitle: Option<CanonicalSubtitlePref>,
}

fn canonicalize_language_prefs(
    audio: Option<&str>,
    subtitle: Option<&str>,
) -> CanonicalLanguagePrefs {
    let audio = audio.and_then(canonicalize_language_value);
    let subtitle = subtitle.and_then(|value| {
        if value.trim().eq_ignore_ascii_case("off") {
            Some(CanonicalSubtitlePref::Off)
        } else {
            canonicalize_language_value(value).map(CanonicalSubtitlePref::Lang)
        }
    });
    CanonicalLanguagePrefs { audio, subtitle }
}

/// Per-fetch memo of the recommendation key's fetch-constant half: a re-sort is a
/// memo hit + the still-growing family-map lookup + tuple compare. Sound only
/// because the cache dies with the fetch that captured its inputs.
#[derive(Default)]
pub(crate) struct StreamSignalCache {
    by_stream_key: HashMap<String, StreamRecommendationKey>,
    reference: Option<ReferenceTitle>,
    /// Also marks the fetch context initialized when the reference title is absent.
    language_prefs: Option<CanonicalLanguagePrefs>,
}

impl StreamSignalCache {
    pub(super) fn rank_new_preview(
        &mut self,
        stream: &mut AddonStream,
        inputs: StreamRecommendationInputs<'_>,
    ) -> Option<StreamRecommendationKey> {
        // Until the final merge, only preview rows populate this per-fetch cache.
        if stream.stream_key.is_empty() || self.by_stream_key.contains_key(&stream.stream_key) {
            return None;
        }
        Some(rank_stream_by_recommendation(stream, inputs, self))
    }

    fn for_stream(
        &mut self,
        stream: &AddonStream,
        inputs: &StreamRecommendationInputs<'_>,
    ) -> StreamRecommendationKey {
        if let Some(cached) = self.by_stream_key.get(&stream.stream_key) {
            return *cached;
        }
        if self.language_prefs.is_none() {
            self.reference = build_reference_title(inputs.match_context.title);
            self.language_prefs = Some(canonicalize_language_prefs(
                inputs.preferred_audio_language,
                inputs.preferred_subtitle_language,
            ));
        }
        let reference = self.reference.as_ref();
        let language_prefs = self.language_prefs.expect("fetch context just initialized");
        let computed = compute_cached_signals(stream, inputs, reference, language_prefs);
        self.by_stream_key
            .insert(stream.stream_key.clone(), computed);
        computed
    }
}

fn compute_cached_signals(
    stream: &AddonStream,
    inputs: &StreamRecommendationInputs<'_>,
    reference: Option<&ReferenceTitle>,
    language_prefs: CanonicalLanguagePrefs,
) -> StreamRecommendationKey {
    let texts = stream.match_texts();
    let flags = texts.flags;
    let source_id = stream.source_id.as_deref().and_then(normalize_source_id);
    let resolution = stream_resolution_priority(stream, flags);
    let episode_match = stream_episode_relevance_priority(stream, inputs.match_context);
    let year_match = stream_year_match(
        texts,
        inputs.match_context.accepted_years,
        inputs.match_context.title,
        inputs.match_context.episode_targets,
    );
    let (language, audio_language_conflict) = stream_language_preference_priority(
        texts.name_title_haystack(),
        language_prefs,
        flags,
        reference,
    );

    StreamRecommendationKey {
        episode_match: episode_match.kind,
        season_claim_verified: episode_match.season_claim_verified,
        year_conflict: std::cmp::Reverse(year_match == StreamYearMatch::Conflicting),
        title_match: stream_title_relevance_score(
            stream,
            inputs.match_context.media_type,
            inputs.match_context.accepted_years,
            reference,
        ),
        viability: resolution.viability,
        audio_language_conflict: std::cmp::Reverse(audio_language_conflict),
        language,
        health: source_id
            .and_then(|id| inputs.source_health_priorities.get(id).copied())
            .unwrap_or(DEFAULT_SOURCE_HEALTH_PRIORITY),
        family: 0,
        title_source_affinity: u8::from(
            inputs.preferred_title_source_id.is_some()
                && source_id == inputs.preferred_title_source_id,
        ) * 3,
        quality: resolution.quality,
        year_verified: year_match == StreamYearMatch::Verified,
        language_bonus: resolution.language_bonus,
        source_priority: source_id
            .and_then(|id| inputs.addon_source_priorities.get(id).copied())
            .unwrap_or(0),
        oversize: std::cmp::Reverse(resolution.oversize),
        seeders: resolution.seeders,
        size_bytes: resolution.size_bytes,
    }
}

fn stream_recommendation_key(
    stream: &AddonStream,
    inputs: &StreamRecommendationInputs<'_>,
    signals: &mut StreamSignalCache,
) -> StreamRecommendationKey {
    let cached = signals.for_stream(stream, inputs);
    // Family priority is the one ranking input still growing between progressive passes — stays per-pass.
    StreamRecommendationKey {
        family: stream
            .stream_family
            .as_deref()
            .and_then(|family| inputs.stream_family_priorities.get(family).copied())
            .unwrap_or(DEFAULT_STREAM_FAMILY_PRIORITY),
        ..cached
    }
}

fn language_label_is_in_title(
    segment: &str,
    token: &str,
    role: &str,
    reference: &ReferenceTitle,
) -> bool {
    if !reference.tokens.contains(role) {
        return false;
    }
    let label_start = token.as_ptr().min(role.as_ptr()) as usize;
    let label_end =
        (token.as_ptr() as usize + token.len()).max(role.as_ptr() as usize + role.len());
    let mut words = segment
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty());
    while let Some(first) = words.next() {
        let mut title = reference.normalized.split_whitespace();
        if title.next() != Some(first) {
            continue;
        }
        let mut rest = words.clone();
        let mut last = first;
        if title.all(|expected| {
            rest.next().is_some_and(|word| {
                last = word;
                word == expected
            })
        }) && first.as_ptr() as usize <= label_start
            && label_end <= last.as_ptr() as usize + last.len()
        {
            return true;
        }
    }
    false
}

fn is_dub_role_word(token: &str) -> bool {
    matches!(token, "dub" | "dubbed")
}

fn is_sub_role_word(token: &str) -> bool {
    matches!(token, "sub" | "subs" | "subbed" | "subtitle" | "subtitles")
}

/// "audio" marks an audio-language role but is not itself a dub hint.
fn is_audio_role_word(token: &str) -> bool {
    token == "audio" || is_dub_role_word(token)
}

fn is_language_role_word(token: &str) -> bool {
    is_audio_role_word(token) || is_sub_role_word(token)
}

/// Language score plus whether the only audio languages named differ from the preferred one.
fn stream_language_preference_priority(
    haystack: &str,
    language_prefs: CanonicalLanguagePrefs,
    flags: StreamFlags,
    reference: Option<&ReferenceTitle>,
) -> (u8, bool) {
    let preferred_audio_language = language_prefs.audio;
    let preferred_subtitle_language = language_prefs.subtitle;

    if preferred_audio_language.is_none() && preferred_subtitle_language.is_none() {
        return (0, false);
    }

    // Track the language memberships while tokenizing instead of allocating a set per stream.
    let mut audio_matches = false;
    let mut other_audio = false;
    let mut subtitle_matches = false;
    let mut has_dub = false;
    let mut has_subtitle_hint = false;
    // Two-letter prose aliases ("de", "en", "pt") are ordinary title words too, so only
    // unambiguous mentions may demote a stream; they still count toward a match.
    let mut record_mention = |canonical: &'static str, role: Option<&str>, unambiguous: bool| {
        let audio_only = role.is_some_and(is_audio_role_word);
        let audio = language_mention_is_audio(role.unwrap_or(""));
        audio_matches |= audio && preferred_audio_language == Some(canonical);
        other_audio |= audio
            && unambiguous
            && preferred_audio_language.is_some_and(|preferred| preferred != canonical);
        subtitle_matches |= !audio_only
            && matches!(
                preferred_subtitle_language,
                Some(CanonicalSubtitlePref::Lang(preferred)) if preferred == canonical
            );
    };
    let is_word_separator = |ch: char| !ch.is_ascii_alphanumeric();
    for segment in haystack.split(['/', '|', '\n', '\r', ';', ',']) {
        let mut tags = segment
            .as_bytes()
            .iter()
            .any(|&b| b == b'[' || b == b'(')
            .then(|| bracketed_language_tags(segment).peekable());
        let mut previous = None;
        let mut tokens = segment
            .split(is_word_separator)
            .filter(|token| !token.is_empty())
            .peekable();
        while let Some(token) = tokens.next() {
            let preceding = previous.replace(token);
            if is_dub_role_word(token) {
                has_dub = true;
            } else if is_sub_role_word(token) {
                has_subtitle_hint = true;
            }
            let bracketed = tags.as_mut().and_then(|tags| {
                let start = token.as_ptr() as usize - segment.as_ptr() as usize;
                while tags.peek().is_some_and(|(range, _)| range.end <= start) {
                    tags.next();
                }
                tags.peek()
                    .filter(|(range, _)| range.contains(&start))
                    .map(|(_, language)| *language)
            });
            let role = tokens
                .peek()
                .copied()
                .filter(|next| is_language_role_word(next))
                .or(preceding);
            let explicit_role = role.is_some_and(is_language_role_word);
            if bracketed.is_none()
                && reference.is_some_and(|reference| {
                    reference.tokens.contains(token)
                        && (!explicit_role
                            || role.is_some_and(|role| {
                                language_label_is_in_title(segment, token, role, reference)
                            }))
                })
            {
                continue;
            }
            // Exact-only codes are evidence inside brackets, never ordinary prose.
            let Some(canonical) = bracketed.or_else(|| canonicalize_language_token(token)) else {
                continue;
            };
            record_mention(
                canonical,
                role,
                bracketed.is_some() || explicit_role || token.len() > 2,
            );
        }
        if !segment.is_ascii() {
            for (range, canonical) in flag_language_tags(segment) {
                let preceding = segment[..range.start]
                    .split(is_word_separator)
                    .rfind(|token| !token.is_empty());
                let role = segment[range.end..]
                    .split(is_word_separator)
                    .find(|token| !token.is_empty())
                    .filter(|next| is_language_role_word(next))
                    .or(preceding);
                record_mention(canonical, role, true);
            }
        }
    }
    // Flags come from the shared `StreamFlags` memo so ranking and the badge score the same vocabulary.
    let has_dual_audio = flags.dual_audio;
    let has_multi_audio = flags.multi_audio;
    let has_multi_sub = flags.multi_sub;
    let mut score = 0;

    if preferred_audio_language.is_some() {
        if audio_matches {
            score += 4;
        } else if has_dual_audio || has_multi_audio {
            score += 2;
        }
    }

    match preferred_subtitle_language {
        Some(CanonicalSubtitlePref::Off) if has_dub || has_dual_audio || has_multi_audio => {
            score += 2;
        }
        Some(CanonicalSubtitlePref::Lang(_)) => {
            if subtitle_matches {
                score += 3;
            } else if has_multi_sub || has_dual_audio || has_multi_audio || has_subtitle_hint {
                score += 1;
            }
        }
        _ => {}
    }

    let audio_conflict = other_audio && !audio_matches && !has_dual_audio && !has_multi_audio;
    (score.min(6), audio_conflict)
}

fn is_title_stop_word(token: &str) -> bool {
    matches!(token, "a" | "an" | "and" | "of" | "on" | "the" | "to")
}

fn is_resolution_token(token: &str) -> bool {
    token
        .strip_suffix('p')
        .and_then(|value| value.parse::<u16>().ok())
        .is_some_and(|value| matches!(value, 480 | 576 | 720 | 1080 | 1440 | 2160))
}

fn is_episode_token(token: &str) -> bool {
    token.split_once('x').is_some_and(|(season, episode)| {
        !season.is_empty()
            && !episode.is_empty()
            && season.chars().all(|ch| ch.is_ascii_digit())
            && episode.chars().all(|ch| ch.is_ascii_digit())
    }) || token
        .strip_prefix('s')
        .and_then(|token| token.split_once('e'))
        .is_some_and(|(season, episode)| {
            !season.is_empty()
                && season.bytes().all(|byte| byte.is_ascii_digit())
                && episode.as_bytes().first().is_some_and(u8::is_ascii_digit)
        })
}

/// Release-tag tokens that stop title tokenization. Must cover every single-token
/// spelling the `StreamFlags` probes use — a missing one becomes a significant-extra
/// penalty. Pinned by `release_tag_spellings_never_count_as_title_extras`.
fn is_title_boundary_token(token: &str) -> bool {
    matches!(
        token,
        "10bit"
            | "aac"
            | "ac3"
            | "amzn"
            | "atmos"
            | "av1"
            | "avc"
            | "bdremux"
            | "bdrip"
            | "bluray"
            | "brrip"
            | "cam"
            | "camrip"
            | "dd"
            | "dd5"
            | "ddp"
            | "dl"
            | "dolby"
            | "dovi"
            | "dsnp"
            | "dts"
            | "dtsx"
            | "dv"
            | "dvdrip"
            | "dvdscr"
            | "eac3"
            | "dualaudio"
            | "ep"
            | "episode"
            | "flac"
            | "h264"
            | "h265"
            | "hd"
            | "hdcam"
            | "hdtc"
            | "hdts"
            | "hdtv"
            | "hdr"
            | "hdr10"
            | "hevc"
            | "hulu"
            | "hybrid"
            | "imax"
            | "mkv"
            | "mp3"
            | "mp4"
            | "multiaudio"
            | "multilang"
            | "multisub"
            | "nf"
            | "opus"
            | "proper"
            | "r5"
            | "repack"
            | "remux"
            | "sdr"
            | "screener"
            | "telecine"
            | "telesync"
            | "truehd"
            | "ts"
            | "uhd"
            | "webrip"
            | "web"
            | "webdl"
            | "x264"
            | "x265"
    ) || is_resolution_token(token)
        || is_episode_token(token)
}

/// Borrow words from the normalized buffer instead of allocating each token.
fn tokenize_title_words(normalized: &str, stop_at_boundary: bool) -> impl Iterator<Item = &str> {
    normalized
        .split_whitespace()
        .take_while(move |token| !stop_at_boundary || !is_title_boundary_token(token))
        .filter(|token| token.len() != 1 || token.chars().all(|ch| ch.is_ascii_digit()))
        .take(12)
}

fn build_title_initialism(words: &[&str]) -> Option<String> {
    let initialism: String = words
        .iter()
        .filter(|word| !is_title_stop_word(word))
        .filter(|word| word.chars().all(|ch| ch.is_ascii_alphabetic()))
        .filter_map(|word| word.chars().next())
        .collect();

    (3..=6).contains(&initialism.len()).then_some(initialism)
}

fn is_neutral_title_extra(token: &str, media_type: &str, accepted_years: &[u16]) -> bool {
    if !accepted_years.is_empty()
        && token.len() == 4
        && token
            .parse::<u16>()
            .is_ok_and(|year| (1900..=2099).contains(&year) && !accepted_years.contains(&year))
    {
        return false;
    }
    // Language/edition tags that must never count as significant title extras.
    // `ray`/`blu`/`vision` stay here rather than in `is_title_boundary_token`:
    // plausible title words that relieve the extra penalty without stopping tokenization.
    is_title_stop_word(token)
        || matches!(
            token,
            "arc"
                | "audio"
                | "batch"
                | "blu"
                | "chapter"
                | "collection"
                | "complete"
                | "cour"
                | "cut"
                | "directors"
                | "dub"
                | "dubbed"
                | "dual"
                | "eng"
                | "english"
                | "extended"
                | "final"
                | "jap"
                | "japanese"
                | "lang"
                | "multi"
                | "pack"
                | "part"
                | "ray"
                | "season"
                | "sub"
                | "subbed"
                | "subtitle"
                | "subtitles"
                | "uncut"
                | "vision"
                | "volume"
                | "vol"
        )
        || token.chars().all(|ch| ch.is_ascii_digit())
        || (!matches!(media_type, "series" | "anime") && matches!(token, "movie" | "film"))
}

fn is_spin_off_title_extra(token: &str, media_type: &str) -> bool {
    matches!(
        token,
        "anthology"
            | "chibi"
            | "junior"
            | "musical"
            | "ona"
            | "ova"
            | "parody"
            | "picture"
            | "recap"
            | "short"
            | "shorts"
            | "special"
            | "specials"
            | "spinoff"
    ) || (matches!(media_type, "series" | "anime") && matches!(token, "movie" | "film"))
}

fn stream_episode_relevance_priority(
    stream: &AddonStream,
    context: StreamMatchContext<'_>,
) -> StreamEpisodeMatch {
    let mut best_match = StreamEpisodeMatch {
        kind: StreamEpisodeMatchKind::None,
        season_claim_verified: false,
    };
    // Ranking and filtering share the query's canonical/absolute target set.
    let texts = stream.match_texts();
    for &(season, episode) in context.episode_targets {
        // Only the canonical season can inherit a numberless "final season" claim.
        let final_season = context.is_final_season && Some(season) == context.canonical_season;
        best_match = best_match.max(stream_episode_match_texts(
            texts,
            season,
            episode,
            final_season,
        ));
        if best_match.kind == StreamEpisodeMatchKind::Exact && best_match.season_claim_verified {
            break;
        }
    }

    best_match
}

/// Reference title tokens computed once per fetch.
struct ReferenceTitle {
    tokens: HashSet<String>,
    initialism: Option<String>,
    normalized: String,
}

fn build_reference_title(title: Option<&str>) -> Option<ReferenceTitle> {
    let normalized = normalize_token_text(title?.trim());
    let words: Vec<_> = tokenize_title_words(&normalized, false).collect();
    let tokens: HashSet<String> = words
        .iter()
        .filter(|word| !is_title_stop_word(word))
        .map(|word| word.to_string())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let initialism = build_title_initialism(&words);
    Some(ReferenceTitle {
        tokens,
        initialism,
        normalized,
    })
}

/// Leading release-group tag (`[SubsPlease] …`): near-universal on releases and never
/// part of the title — strip it so the group name escapes the significant-extra penalty.
fn strip_leading_group_tag(candidate: &str) -> &str {
    let trimmed = candidate.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return trimmed;
    };
    let Some(end) = rest.find(']') else {
        return trimmed;
    };
    if end == 0 || end > 48 {
        return trimmed;
    }
    rest[end + 1..].trim_start()
}

fn normalize_token_text_into(value: &str, out: &mut String) {
    out.clear();
    out.reserve(value.len());
    for ch in value.chars() {
        out.push(if ch.is_ascii_alphanumeric() {
            ch.to_ascii_lowercase()
        } else {
            ' '
        });
    }
}

fn stream_title_relevance_score(
    stream: &AddonStream,
    media_type: &str,
    accepted_years: &[u16],
    reference: Option<&ReferenceTitle>,
) -> i8 {
    let Some(reference) = reference else {
        return 0;
    };
    let reference_tokens = &reference.tokens;
    let reference_initialism = reference.initialism.as_deref();
    let mut best_score = 0;
    let mut normalized = String::new();

    for candidate in [
        stream.name.as_deref(),
        stream.title.as_deref(),
        stream
            .behavior_hints
            .as_ref()
            .and_then(|hints| hints.filename.as_deref()),
    ]
    .into_iter()
    .flatten()
    {
        let candidate = strip_leading_group_tag(candidate);
        normalize_token_text_into(candidate, &mut normalized);
        let mut candidate_tokens = [""; 12];
        let mut token_count = 0usize;
        for word in tokenize_title_words(&normalized, true).filter(|word| !is_title_stop_word(word))
        {
            candidate_tokens[token_count] = word;
            token_count += 1;
        }
        if token_count == 0 {
            continue;
        }
        let tokens = &mut candidate_tokens[..token_count];
        tokens.sort_unstable();
        let mut unique_count = 1usize;
        for idx in 1..token_count {
            if tokens[idx] != tokens[unique_count - 1] {
                tokens[unique_count] = tokens[idx];
                unique_count += 1;
            }
        }
        let candidate_tokens = &tokens[..unique_count];

        let mut overlap_count = 0;
        let mut has_spin_off_marker = false;
        let mut significant_extra_count = 0;
        let mut initialism_match = false;
        for &token in candidate_tokens {
            if reference_initialism == Some(token) {
                initialism_match = true;
            }
            if reference_tokens.contains(token) {
                overlap_count += 1;
            } else {
                has_spin_off_marker =
                    has_spin_off_marker || is_spin_off_title_extra(token, media_type);
                if reference_initialism != Some(token)
                    && !is_neutral_title_extra(token, media_type, accepted_years)
                {
                    significant_extra_count += 1;
                }
            }
        }

        if overlap_count == 0 && !initialism_match {
            continue;
        }

        let mut score = if overlap_count >= reference_tokens.len() {
            4
        } else if overlap_count * 3 >= reference_tokens.len() * 2 {
            3
        } else {
            2
        };

        if has_spin_off_marker {
            score -= 5;
        } else if significant_extra_count > 0 && reference_tokens.len() <= 2 {
            score -= 2;
        } else if significant_extra_count > 1 {
            score -= 1;
        }

        // Bare numbers can be episode labels on series; only movie sequels are unambiguous.
        if !matches!(media_type, "series" | "anime") && overlap_count >= reference_tokens.len() {
            let mut words = candidate
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .filter(|word| !word.is_empty())
                .zip(normalized.split_whitespace())
                .take_while(|(_, token)| !is_title_boundary_token(token))
                .peekable();
            while let Some((_, token)) = words.next() {
                if !reference_tokens.contains(token) {
                    continue;
                }
                if words.peek().is_some_and(|(raw, token)| {
                    if reference
                        .normalized
                        .split_whitespace()
                        .any(|word| word == *token)
                    {
                        return false;
                    }
                    let small_number = token
                        .parse::<u8>()
                        .is_ok_and(|number| (1..=20).contains(&number));
                    let roman = matches!(
                        *token,
                        "ii" | "iii" | "iv" | "v" | "vi" | "vii" | "viii" | "ix" | "x"
                    );
                    if !small_number && !roman {
                        return false;
                    }
                    let end = raw.as_ptr() as usize - candidate.as_ptr() as usize + raw.len();
                    let suffix = &candidate[end..];
                    let next = suffix
                        .split(|ch: char| !ch.is_ascii_alphanumeric())
                        .find(|word| !word.is_empty());
                    let decimal = small_number
                        && suffix.starts_with('.')
                        && next.is_some_and(|next| {
                            next.parse::<u16>()
                                .is_ok_and(|number| !(1900..=2100).contains(&number))
                        });
                    let size_or_quality = next.is_some_and(|next| {
                        ["b", "kb", "kib", "mb", "mib", "gb", "gib", "tb", "tib", "k"]
                            .iter()
                            .any(|unit| next.eq_ignore_ascii_case(unit))
                    });
                    !decimal && !size_or_quality
                }) {
                    score = score.min(2);
                    break;
                }
            }
        }

        best_score = best_score.max(score);
        if best_score == 4 {
            break;
        }
    }

    best_score
}

fn set_stream_match_badges(stream: &mut AddonStream, episode: StreamEpisodeMatchKind, title: i8) {
    use StreamEpisodeMatchKind as Episode;
    use StreamMatchBadgeKind as Badge;
    use StreamMatchTier as Tier;

    let (episode_badge, mut tier) = match episode {
        Episode::Exact => (Some(Badge::Episode), Some(Tier::Exact)),
        Episode::EpisodeRange => (Some(Badge::Range), Some(Tier::EpisodeRange)),
        Episode::SeasonPack => {
            let multi_season = stream
                .match_summary
                .as_ref()
                .is_some_and(|summary| summary.pack_coverage.seasons.len() > 1);
            (
                Some(if multi_season {
                    Badge::MultiSeason
                } else {
                    Badge::Season
                }),
                Some(Tier::SeasonPack),
            )
        }
        Episode::None => (None, None),
    };
    stream.match_badge_kinds.clear();
    stream.match_badge_kinds.extend(episode_badge);
    if title >= 4 {
        stream.match_badge_kinds.push(Badge::Title);
        tier = tier.or(Some(Tier::Title));
    } else if title >= 2 {
        stream.match_badge_kinds.push(Badge::TitlePartial);
    }
    stream.match_tier = tier;
    stream.show_pack_badge =
        stream.presentation.is_batch && matches!(episode, Episode::None | Episode::Exact);
}

/// The selector row renders at most this many reason chips.
const MAX_RECOMMENDATION_REASONS: usize = 2;

fn recommendation_reasons_from_key(
    key: &StreamRecommendationKey,
    reasons: &mut Vec<StreamRecommendationReason>,
) {
    use StreamRecommendationReason as Reason;
    reasons.clear();
    reasons.reserve_exact(MAX_RECOMMENDATION_REASONS);

    // Match and delivery facts already have dedicated row badges.
    reasons.extend(
        [
            match key.health {
                3 => Some(Reason::VerifiedSource),
                1 => Some(Reason::SourceIssues),
                0 => Some(Reason::SourceCooling),
                _ => None,
            },
            match key.family {
                4 => Some(Reason::ProvenReleaseGroup),
                1 => Some(Reason::ReleaseGroupIssues),
                0 => Some(Reason::ReleaseGroupCooling),
                _ => None,
            },
            (key.title_source_affinity > 0).then_some(Reason::TitleAffinity),
            if key.language >= 4 {
                Some(Reason::LanguageMatch)
            } else if key.language >= 2 {
                Some(Reason::LanguageFlexible)
            } else {
                None
            },
            if key.quality >= 400 {
                Some(Reason::TopQuality)
            } else if key.quality >= 250 {
                Some(Reason::GoodQuality)
            } else {
                None
            },
            (key.source_priority > 0).then_some(Reason::PreferredSource),
        ]
        .into_iter()
        .flatten()
        .take(MAX_RECOMMENDATION_REASONS),
    );

    // "Fallback" only when the row has nothing else going for it.
    if reasons.is_empty()
        && key.episode_match == StreamEpisodeMatchKind::None
        && key.title_match < 2
    {
        reasons.push(Reason::Fallback);
    }
}

pub(crate) fn rank_stream_by_recommendation(
    stream: &mut AddonStream,
    inputs: StreamRecommendationInputs<'_>,
    signals: &mut StreamSignalCache,
) -> StreamRecommendationKey {
    let key = stream_recommendation_key(stream, &inputs, signals);
    let selection_priority = Some(SelectionPriority {
        episode_match: key.episode_match,
        season_claim_verified: key.season_claim_verified,
        year_not_conflicting: !key.year_conflict.0,
        title_match: key.title_match,
        viability: key.viability,
        language: key.language,
    });
    // Probes need selection priority, but never display badges, coverage or reasons.
    if inputs.resolve_only {
        stream.selection_priority = selection_priority;
        return key;
    }
    // Match facts are fetch-constant; retain their owned coverage and badge buffers.
    if stream.selection_priority != selection_priority {
        stream.match_summary = stream
            .match_texts()
            .pack_coverage
            .clone()
            .map(|pack_coverage| StreamMatchSummary { pack_coverage });
        set_stream_match_badges(stream, key.episode_match, key.title_match);
        stream.selection_priority = selection_priority;
    }
    recommendation_reasons_from_key(&key, &mut stream.recommendation_reasons);
    key
}

pub(crate) fn sort_streams_by_recommendation(
    streams: &mut [AddonStream],
    inputs: StreamRecommendationInputs<'_>,
    signals: &mut StreamSignalCache,
) {
    for stream in streams.iter_mut() {
        rank_stream_by_recommendation(stream, inputs, signals);
    }
    // P2P rows follow playable rows; stable ties retain declaration order.
    streams.sort_by_cached_key(|stream| {
        stream_recommendation_key(stream, &inputs, signals)
            .sort_key(stream.presentation.is_instantly_playable)
    });
}

#[cfg(test)]
mod tests;
