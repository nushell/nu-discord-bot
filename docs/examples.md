# Things to try with `/nu`

Examples that show off what Nushell can do. Paste a one-liner after
`/nu code:`. For the ones that span several lines, type `/nu` on its own and
paste them into the box that opens.

`cargo test` runs every example on this page through the real sandbox
(`documented_examples_work` in `src/sandbox.rs`), so they keep working when
Nushell is updated. The outputs shown are what the bot replies with; dates and
random values will differ.

## Look around

The sandbox has a few sample files in memory (see the README).

```nu
ls
```

```
╭───┬─────────────┬──────┬───────┬────────────╮
│ # │    name     │ type │ size  │  modified  │
├───┼─────────────┼──────┼───────┼────────────┤
│ 0 │ data        │ dir  │   0 B │ a year ago │
│ 1 │ logs        │ dir  │   0 B │ a year ago │
│ 2 │ welcome.txt │ file │ 751 B │ a year ago │
╰───┴─────────────┴──────┴───────┴────────────╯
```

```nu
open welcome.txt
```

`version` shows which Nushell the bot runs and how it was built.

```nu
version
```

Every one of Nushell's experimental options is on (the deprecated `example`
does nothing):

```nu
debug experimental-options | select identifier enabled status
```

```
╭───┬─────────────────────────────┬─────────┬────────────────────╮
│ # │         identifier          │ enabled │       status       │
├───┼─────────────────────────────┼─────────┼────────────────────┤
│ 0 │ example                     │ false   │ deprecated-discard │
│ 1 │ dc-glob                     │ true    │ opt-in             │
│ 2 │ reorder-cell-paths          │ true    │ opt-out            │
│ 3 │ pipefail                    │ true    │ opt-out            │
│ 4 │ enforce-runtime-annotations │ true    │ opt-out            │
│ 5 │ native-clip                 │ true    │ opt-in             │
│ 6 │ cell-path-types             │ true    │ opt-in             │
╰───┴─────────────────────────────┴─────────┴────────────────────╯
```

`$env` and `$nu` describe the sandbox, not the machine hosting the bot.

```nu
$env
```

```
╭────────────┬────────────────────╮
│ HOME       │ /                  │
│ NU_VERSION │ 0.117.0            │
│ PWD        │ /                  │
│ config     │ {record 39 fields} │
╰────────────┴────────────────────╯
```

```nu
$nu
```

## Tables from files

Who's over 40?

```nu
open data/people.csv | where age > 40 | sort-by age -r
```

```
╭───┬───────┬─────┬─────────┬──────────┬────────────╮
│ # │ name  │ age │  city   │ language │   joined   │
├───┼───────┼─────┼─────────┼──────────┼────────────┤
│ 0 │ Dana  │  52 │ Toronto │ C        │ 2014-05-09 │
│ 1 │ Hana  │  47 │ Osaka   │ Rust     │ 2015-10-05 │
│ 2 │ Chidi │  45 │ Lagos   │ Go       │ 2016-07-01 │
│ 3 │ Eli   │  41 │ Austin  │ Haskell  │ 2018-01-30 │
╰───┴───────┴─────┴─────────┴──────────┴────────────╯
```

A quick chart:

```nu
open data/people.csv | histogram language
```

```
╭───┬────────────┬───────┬──────────┬────────────┬───────────────────────────╮
│ # │  language  │ count │ quantile │ percentage │         frequency         │
├───┼────────────┼───────┼──────────┼────────────┼───────────────────────────┤
│ 0 │ Rust       │     2 │     0.25 │ 25.00%     │ ************************* │
│ 1 │ C          │     1 │     0.12 │ 12.50%     │ ************              │
│ 2 │ Go         │     1 │     0.12 │ 12.50%     │ ************              │
│ 3 │ Haskell    │     1 │     0.12 │ 12.50%     │ ************              │
│ 4 │ Nushell    │     1 │     0.12 │ 12.50%     │ ************              │
│ 5 │ Python     │     1 │     0.12 │ 12.50%     │ ************              │
│ 6 │ TypeScript │     1 │     0.12 │ 12.50%     │ ************              │
╰───┴────────────┴───────┴──────────┴────────────┴───────────────────────────╯
```

How long is a year on each planet?

```nu
open data/planets.json | insert years {|p| $p.orbit.period_days / 365.25 | math round -p 1 } | select name years
```

```
╭───┬─────────┬────────╮
│ # │  name   │ years  │
├───┼─────────┼────────┤
│ 0 │ Mercury │   0.20 │
│ 1 │ Venus   │   0.60 │
│ 2 │ Earth   │   1.00 │
│ 3 │ Mars    │   1.90 │
│ 4 │ Jupiter │  11.90 │
│ 5 │ Saturn  │  29.50 │
│ 6 │ Uranus  │  84.00 │
│ 7 │ Neptune │ 164.80 │
╰───┴─────────┴────────╯
```

```nu
open data/planets.json | where rings | get name
```

What's the stock worth?

```nu
open data/inventory.nuon | insert total {|r| $r.qty * $r.price } | sort-by total -r
```

```
╭───┬──────────┬─────┬────────┬────────────────┬────────╮
│ # │   item   │ qty │ price  │      tags      │ total  │
├───┼──────────┼─────┼────────┼────────────────┼────────┤
│ 0 │ monitor  │   4 │ 229.00 │ [list 1 item]  │ 916.00 │
│ 1 │ keyboard │  12 │  49.99 │ [list 2 items] │ 599.88 │
│ 2 │ mouse    │  30 │  19.50 │ [list 2 items] │ 585.00 │
│ 3 │ cable    │ 120 │   4.25 │ [list 1 item]  │ 510.00 │
╰───┴──────────┴─────┴────────┴────────────────┴────────╯
```

```nu
open data/services.yaml | get services | where replicas > 2 | select name image replicas
```

```nu
ls **/* | where type == file | sort-by size -r
```

## Dig through a log

```nu
open logs/app.log | lines | parse "{date} {time} {level} {message}" | where level == ERROR | select time message
```

```
╭───┬──────────┬─────────────────────────────────╮
│ # │   time   │             message             │
├───┼──────────┼─────────────────────────────────┤
│ 0 │ 09:02:13 │ failed to send email to user 42 │
│ 1 │ 11:45:09 │ payment service timed out       │
╰───┴──────────┴─────────────────────────────────╯
```

```nu
open logs/app.log | lines | parse "{date} {time} {level} {message}" | get level | uniq --count
```

```
╭───┬───────┬───────╮
│ # │ value │ count │
├───┼───────┼───────┤
│ 0 │ INFO  │     5 │
│ 1 │ WARN  │     2 │
│ 2 │ ERROR │     2 │
╰───┴───────┴───────╯
```

## Convert between formats

```nu
open data/config.toml | update server.port 9090 | to yaml
```

```nu
open data/people.csv | first 3 | to md
```

```
| name | age | city | language | joined |
| --- | --- | --- | --- | --- |
| Ana | 36 | Lisbon | Rust | 2019-03-14 |
| Bo | 29 | Oslo | Python | 2021-11-23 |
| Chidi | 45 | Lagos | Go | 2016-07-01 |
```

Save a file and read it back (it's gone after the reply):

```nu
open data/people.csv | where language == Rust | save rustaceans.json; open rustaceans.json --raw
```

```nu
"name,lang\nnu,rust\nbot,rust" | from csv
```

```nu
"https://www.nushell.sh/book/?lang=en#tables" | url parse | select host path query
```

```
╭───────┬────────────────╮
│ host  │ www.nushell.sh │
│ path  │ /book/         │
│ query │ lang=en        │
╰───────┴────────────────╯
```

## The language

FizzBuzz with `match`:

```nu
1..15 | each {|n| match [($n mod 3) ($n mod 5)] { [0 0] => "FizzBuzz", [0 _] => "Fizz", [_ 0] => "Buzz", _ => $n } } | str join " "
```

```
1 2 Fizz 4 Buzz Fizz 7 8 Fizz Buzz 11 Fizz 13 14 FizzBuzz
```

Fibonacci with `generate`:

```nu
generate {|f| {out: $f.0, next: [$f.1 ($f.0 + $f.1)]} } [0 1] | first 15 | str join " "
```

```
0 1 1 2 3 5 8 13 21 34 55 89 144 233 377
```

Your own command, with a typed parameter and a flag (several lines, so use
`/nu` on its own):

```nu
def greet [name: string, --shout] {
    let msg = $"Hello, ($name)!"
    if $shout { $msg | str upcase } else { $msg }
}
greet Discord --shout
```

```
HELLO, DISCORD!
```

```nu
open data/people.csv | sort-by age | each {|p| $"($p.name) is ($p.age) and writes ($p.language)" }
```

```nu
"Nushell is pretty great" | split words | each { str reverse } | str join " "
```

```
llehsuN si ytterp taerg
```

```nu
"the quick brown fox jumps over the lazy dog" | split chars | where $it != " " | uniq --count | sort-by count -r | first 5
```

## Units, dates and maths

```nu
10min + 2hr + 30sec
```

```
2hr 10min 30sec
```

```nu
4.5GB + 512MB
```

```
5.0 GB
```

```nu
[3 1 4 1 5 9 2 6 5 3 5] | {avg: ($in | math avg), median: ($in | math median), max: ($in | math max)}
```

```
╭────────┬──────╮
│ avg    │ 4.00 │
│ median │ 4    │
│ max    │ 9    │
╰────────┴──────╯
```

How long until New Year?

```nu
let next = (date now | format date "%Y" | into int) + 1
($"($next)-01-01" | into datetime) - (date now)
```

```nu
date now | date to-timezone "Asia/Tokyo"
```

```nu
cal
```

```nu
"nushell" | hash sha256
```

```
33343eacfe0fc41b3328be6ba8c8ae1a2179c6db8dc9a706526c90c798abebc9
```

```nu
random uuid
```

## Change the settings

Settings live in `$env.config`, and changing them works as usual. Colours stay
off, since Discord can't show them.

```nu
$env.config.table.mode = "light"; open data/people.csv | first 3
```

```
 #   name    age    city    language     joined
──────────────────────────────────────────────────
 0   Ana      36   Lisbon   Rust       2019-03-14
 1   Bo       29   Oslo     Python     2021-11-23
 2   Chidi    45   Lagos    Go         2016-07-01
```

```nu
$env.config.table.mode = "with_love"; open data/planets.json | first 3 | select name type
```

```
❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤
 # ❤  name   ❤ type
❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤
 0 ❤ Mercury ❤ rocky
 1 ❤ Venus   ❤ rocky
 2 ❤ Earth   ❤ rocky
❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤❤
```

```nu
$env.config.table.mode = "compact"; open data/planets.json | where rings | select name type
```

## Friendly errors

Nushell points at exactly what went wrong.

<!-- error -->
```nu
open data/people.csv | get nonexistent
```

```
Error: nu::shell::column_not_found

  x Cannot find column 'nonexistent'
   ,-[discord:1:1]
 1 | open data/people.csv | get nonexistent
   : ^^|^                       ^^^^^|^^^^^
   :   |                             `-- column 'nonexistent' is missing in one or more values
   :   `-- value originates here
   `----
  help: If some rows have this column, try using 'nonexistent?' for optional
        access, or pre-fill using the `default` command
```

<!-- error -->
```nu
"5" + 5
```

```
Error: nu::parser::operator_incompatible_types

  x Types 'string' and 'int' are not compatible for the '+' operator.
   ,-[discord:1:1]
 1 | "5" + 5
   : ^|^ | |
   :  |  | `-- int
   :  |  `-- does not operate between 'string' and 'int'
   :  `-- string
   `----
```

## Help

`help commands` lists everything available, and `help <command>` explains
one (long help carries on over several messages, and is cut off after five).

```nu
help commands | where category == formats | get name | str join ", "
```

```
decode base32, decode base32hex, decode base64, decode hex, encode base32, encode base32hex, encode base64, encode hex, from, from csv, from json, from md, from nuon, from ssv, from toml, from tsv, from xml, from yaml, from yml, to, to csv, to json, to md, to nuon, to text, to toml, to tsv, to txt, to xml, to yaml, to yml
```

```nu
help str
```
