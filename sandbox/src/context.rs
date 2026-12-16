//! The sandboxed nushell engine the bot evaluates user code in.
//!
//! This code runs inside a WebAssembly sandbox (see the bot's `src/sandbox.rs`),
//! which is the real security boundary: the guest has no filesystem, network
//! or environment access at all. The command list below is a second layer, and
//! also keeps the bot's behaviour predictable for users:
//!
//! 1. **Compile time.** `Cargo.toml` builds every nushell crate with
//!    `default-features = false`, so the `os`, `network` and `sqlite`
//!    features are off. Nushell's own `ls`, `open`, `save`, `rm`, `cd`,
//!    `http get`, `run-external`, `exec`, `ps`, `sys` and the clipboard and
//!    terminal commands are not compiled into the binary at all. The sandbox
//!    has its own `ls`, `open`, `save`, `cd` and `pwd` instead, which only
//!    see an in-memory filesystem (`fs_commands.rs`, `vfs.rs`).
//! 2. **Run time.** Only the commands listed below are registered in the
//!    engine. Anything that is not listed here does not exist as far as user
//!    code is concerned, even if it was compiled in.
//!
//! Commands that are deliberately NOT registered, and why:
//!
//! * `source`, `source-env`, `use`, `overlay use`, `module`, `export *`
//!   and `run`: the parser resolves and reads files from disk while parsing
//!   these, before any of our checks can run.
//! * `path exists`, `path type`, `path expand` and `path self`: they look
//!   at the real (empty) filesystem, not the in-memory one, so they would
//!   give misleading answers.
//! * `metadata set`: it can point a value's metadata at an arbitrary file,
//!   which `to toml` then reads back.
//! * `exit`, `panic`: they would just end the instance with no output.
//! * `print`: it lives in nu-cli and writes to the *bot's* stdout rather than
//!   the reply, so it is useless here.
//! * `job *`, `par-each`: they need threads, which the sandbox doesn't have.
//! * `config *`, `load-env`, `with-env`, `debug env`, `debug info`,
//!   `view files`, `inspect` (writes to stderr), `tee` (can write to stdout),
//!   `is-admin`, `tutor`.
//!
//! The host's environment (including `DISCORD_TOKEN`) is never visible here:
//! the WebAssembly instance gets an empty environment, and the engine doesn't
//! import it anyway. `$env` and `$nu` start with sandbox values instead (see
//! `eval.rs`). All of Nushell's experimental options are on (see
//! `create_sandboxed_context`). `version` is registered. Besides the Nushell version it
//! reports how the sandbox was built: the Rust version, the build time and the
//! OS it was compiled on, which is usually the machine hosting the bot.

use crate::fs_commands;
use nu_cmd_extra::*;
use nu_cmd_lang::*;
use nu_command::*;
use nu_protocol::{
    Config, UseAnsiColoring,
    engine::{EngineState, StateWorkingSet},
};

pub fn create_sandboxed_context() -> EngineState {
    // Turn on all of Nushell's experimental options, as
    // `nu --experimental-options all` does (deprecated ones stay off).
    // SAFETY: options may only change while starting up, before any code
    // runs. Every run is a fresh WebAssembly instance, so this is start-up;
    // the native tests call it repeatedly, always with the same value.
    unsafe { nu_experimental::set_all(true) };

    let mut engine_state = EngineState::new();

    // Plain text only: Discord code blocks can't render ANSI escapes.
    let config = Config {
        use_ansi_coloring: UseAnsiColoring::False,
        ..Config::default()
    };
    engine_state.set_config(config);

    let delta = {
        let mut working_set = StateWorkingSet::new(&engine_state);

        macro_rules! bind_command {
            ( $( $command:expr ),* $(,)? ) => {
                $( working_set.add_decl(Box::new($command)); )*
            };
        }

        // Language core (nu-cmd-lang)
        bind_command! {
            Alias,
            Break,
            Collect,
            Const,
            Continue,
            Def,
            Describe,
            Do,
            Echo,
            Error,
            ErrorMake,
            Extern,
            For,
            Hide,
            HideEnv,
            If,
            Ignore,
            Let,
            Loop,
            Match,
            Mut,
            Return,
            Scope,
            ScopeAliases,
            ScopeCommands,
            ScopeExterns,
            ScopeModules,
            ScopeVariables,
            Try,
            TypeKeyword,
            Version,
            While,
        };

        // Charts
        bind_command! {
            Histogram,
        };

        // Filters
        bind_command! {
            All,
            Any,
            Append,
            ChunkBy,
            Chunks,
            Columns,
            Combinations,
            Compact,
            Default,
            Difference,
            Drop,
            DropColumn,
            DropNth,
            Each,
            Enumerate,
            Every,
            Find,
            First,
            Flatten,
            Get,
            GroupBy,
            Headers,
            Insert,
            Interleave,
            Intersect,
            IsEmpty,
            IsNotEmpty,
            Items,
            Join,
            Last,
            Length,
            Lines,
            Merge,
            MergeDeep,
            Move,
            Peek,
            Permutations,
            Prepend,
            Reduce,
            Reject,
            Rename,
            Reverse,
            Select,
            Shuffle,
            Skip,
            SkipUntil,
            SkipWhile,
            Slice,
            Sort,
            SortBy,
            SplitList,
            Take,
            TakeUntil,
            TakeWhile,
            Transpose,
            Union,
            Uniq,
            UniqBy,
            Update,
            Upsert,
            Values,
            Where,
            Window,
            Wrap,
            Zip,
        };

        // Help
        bind_command! {
            Help,
            HelpAliases,
            HelpCommands,
            HelpEscapes,
            HelpExterns,
            HelpModules,
            HelpOperators,
            HelpPipeAndRedirect,
        };

        // Debug (only the pure, introspective ones)
        bind_command! {
            Ast,
            Debug,
            DebugExperimentalOptions,
            Explain,
            Metadata,
            TimeIt,
            ViewIr,
            ViewSource,
        };

        // Path: string manipulation only, nothing that touches the filesystem
        bind_command! {
            Path,
            PathBasename,
            PathDirname,
            PathJoin,
            PathParse,
            PathRelativeTo,
            PathSplit,
        };

        // Strings
        bind_command! {
            Ansi,
            AnsiStrip,
            Char,
            Decode,
            DecodeBase32,
            DecodeBase32Hex,
            DecodeBase64,
            DecodeHex,
            Detect,
            DetectColumns,
            DetectType,
            Encode,
            EncodeBase32,
            EncodeBase32Hex,
            EncodeBase64,
            EncodeHex,
            Format,
            FormatDate,
            FormatDuration,
            FormatFilesize,
            Parse,
            Split,
            SplitChars,
            SplitColumn,
            SplitRow,
            SplitWords,
            Str,
            StrCapitalize,
            StrContains,
            StrDistance,
            StrDowncase,
            StrEndswith,
            StrEscapeRegex,
            StrExpand,
            StrIndexOf,
            StrJoin,
            StrLength,
            StrReplace,
            StrReverse,
            StrStartsWith,
            StrStats,
            StrSubstring,
            StrTrim,
            StrUpcase,
        };

        // Date
        bind_command! {
            Date,
            DateFromHuman,
            DateHumanize,
            DateListTimezones,
            DateNow,
            DateToTimezone,
        };

        // Formats
        bind_command! {
            From,
            FromCsv,
            FromJson,
            FromMd,
            FromNuon,
            FromSsv,
            FromToml,
            FromTsv,
            FromXml,
            FROM_YAML,
            FROM_YML,
            To,
            ToCsv,
            ToJson,
            ToMd,
            ToNuon,
            TO_TEXT,
            TO_TXT,
            ToToml,
            ToTsv,
            ToXml,
            TO_YAML,
            TO_YML,
        };

        // Viewers
        bind_command! {
            Griddle,
            Table,
        };

        // Conversions
        bind_command! {
            Fill,
            Into,
            IntoBinary,
            IntoBool,
            IntoCellPath,
            IntoDatetime,
            IntoDuration,
            IntoFilesize,
            IntoFloat,
            IntoInt,
            IntoRecord,
            IntoString,
            IntoValue,
            SplitCellPath,
        };

        // Records
        bind_command! {
            RecordCommand,
            RecordApply,
            RecordEach,
            RecordWalk,
            RecordWhere,
        };

        // Math
        bind_command! {
            Math,
            MathAbs,
            MathAvg,
            MathCbrt,
            MathCeil,
            MathFloor,
            MathLog,
            MathMax,
            MathMedian,
            MathMin,
            MathMode,
            MathProduct,
            MathRound,
            MathSqrt,
            MathStddev,
            MathSum,
            MathVariance,
        };

        // Bytes
        bind_command! {
            Bytes,
            BytesAdd,
            BytesAt,
            BytesBuild,
            BytesCollect,
            BytesEndsWith,
            BytesIndexOf,
            BytesLen,
            BytesRemove,
            BytesReplace,
            BytesReverse,
            BytesSplit,
            BytesStartsWith,
        };

        // URL parsing/building (no network access)
        bind_command! {
            Url,
            UrlBuildQuery,
            UrlDecode,
            UrlEncode,
            UrlJoin,
            UrlParse,
            UrlSplitQuery,
        };

        // Random
        bind_command! {
            Random,
            RandomBool,
            RandomChars,
            RandomFloat,
            RandomInt,
            RandomUuid,
        };

        // Generators
        bind_command! {
            Cal,
            Generate,
            Seq,
            SeqChar,
            SeqDate,
        };

        // Hash
        bind_command! {
            Hash,
            HashMd5::default(),
            HashSha256::default(),
            HashSha512::default(),
        };

        // Extra commands (nu-cmd-extra)
        bind_command! {
            Bits,
            BitsAnd,
            BitsNot,
            BitsOr,
            BitsRol,
            BitsRor,
            BitsShl,
            BitsShr,
            BitsXor,
            MathArcCos,
            MathArcCosH,
            MathArcSin,
            MathArcSinH,
            MathArcTan,
            MathArcTanH,
            MathCos,
            MathCosH,
            MathExp,
            MathLn,
            MathSin,
            MathSinH,
            MathTan,
            MathTanH,
        };

        // The sandbox's own filesystem commands, which work on an in-memory
        // filesystem instead of a disk (see fs_commands.rs and vfs.rs).
        bind_command! {
            fs_commands::Cd,
            fs_commands::Ls,
            fs_commands::Open,
            fs_commands::Pwd,
            fs_commands::Save,
        };

        working_set.render()
    };

    if let Err(err) = engine_state.merge_delta(delta) {
        eprintln!("Error creating sandboxed context: {err:?}");
    }

    engine_state.table_decl_id = engine_state.find_decl(b"table", &[]);

    engine_state
}
