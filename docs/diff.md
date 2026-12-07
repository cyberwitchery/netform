# diff model

`netform_diff` computes deterministic edits from two `netform_ir::Document` values.

top-level drift is exposed as `Diff.has_changes`.

## normalization

`DiffOptions` uses an explicit ordered step pipeline. `config-diff` turns on one step per flag
and runs them in this order, whatever the order of the flags:

- `ignore_comments` (`--ignore-comments`): drops the lines the dialect classifies as comments.
- `ignore_blank_lines` (`--ignore-blank-lines`): drops lines that are empty or only whitespace.
- `collapse_internal_whitespace` (`--normalize-whitespace`): joins a line's words with single
  spaces, which also drops trailing whitespace. indentation is kept.
- `trim_trailing_whitespace` (`--trim-trailing-whitespace`): drops trailing whitespace.
- `normalize_leading_whitespace` (`--normalize-leading-whitespace`): rewrites indentation as
  spaces, a tab counting as four.

applied steps are recorded in `Diff.normalization_steps`. normalized text is only compared: reports
and plans print each line as written.

no step changes or drops literal text, such as the body lines of a multi-line banner or the lines a
multi-line quoted value continues on; the `banner` line itself is normalized. on FortiOS and Junos
the whitespace steps also leave a quoted value as it is on a line it shares with configuration;
whitespace between words and after a closing quote is still normalized. the other dialects treat a
quote as plain text. with this FortiOS `a.conf`, and a `b.conf` that has single spaces in both `set`
lines, only the quoted value is reported:

```text
config firewall policy
    edit 1
        set name  "web"
        set comments "allow  web"
    next
end
```

```text
$ config-diff --normalize-whitespace a.conf b.conf
--- a.conf
+++ b.conf
@@ replace 1 line(s) at key 0x4f67837938ed09fa -> 1 line(s) at key 0x4f67837938ed09fa @@
-         set comments "allow  web"
+         set comments "allow web"
```

## order policy

ordering is explicit and reproducible through `OrderPolicyConfig`: a default (`--order-policy`,
`ordered` unless set) and per-context overrides (`--policy-override`). resolved policy config is
emitted in `Diff.order_policy`.

a policy governs one level: the top-level lines, or the children of one block. a line's key is the
dialect's key hint where it has one (FortiOS `set name` keys on `name`, EOS `ntp server` on its
address), otherwise its normalized text, and it is scoped to the line's parent block.

- `ordered` (the default): siblings pair on their key, in order, and a delete and an insert at the
  same place are one replace, so a line changed in place is a replace.
- `unordered`: siblings pair on their normalized text, blocks on their header, in any order. a line
  whose text changes is a delete and an insert.
- `keyed-stable`: siblings pair on their key, in any order. a line that keeps its key but changes
  its value is a replace; any other change is a delete and an insert.

what each reports, the same at the top level and inside blocks:

| change | `ordered` | `unordered` | `keyed-stable` |
| --- | --- | --- | --- |
| siblings swap places | the moved lines, deleted and inserted | nothing | nothing |
| a line moves into a sibling block | deleted under one, inserted under the other | same | same |
| a repeated identical line gains or loses a copy | one insert or one delete | same | same |

findings mark where the engine guesses, at the path of the left-hand sibling concerned. a pairing the
rule forces is not a guess: an identical pair, a key that occurs once in its gap on each side, a run
with only deletes or only inserts. where the engine picks one of several candidates that would give
different edits, the sibling it paired gets an `ambiguous_key_match` warning: under `ordered`, a pair
on key whose key occurs more than once in its gap (below) on either side; under `unordered` and
`keyed-stable`, a pair of differing siblings where the candidates that share their key differ on
either side, a block paired with a leaf of its key included. with the generic dialect,
`r / 1 / r / 2` against `r / 3 / r / 4` (each `r` a block with one child) gets one on each `r`, and
`r / 1 / r / 2` against a bare `r` one on the first `r`, under every policy.

these findings are the same at the top level and inside blocks, under every policy, and under
`unordered` and `keyed-stable` they flag the same pairs whichever file comes first. `r / 1`, `r`, `t`
against `t`, `r / 3` gets none either way: the two blocks pair, and the leaf `r` is deleted.

under `ordered`, siblings the rule below leaves unpaired are compared once more, run by run, by a
fallback that may pair them out of order. as no sibling deleted in a run shares a key with one
inserted in it, and a line's key carries its parent's, this pairs nothing unless an override makes
the run `unordered`, which pairs blocks on their header text and lines on their text. a line in a
comment or literal region keys apart from a content line of the same text, so with IOS XE,
`banner motd ^C` / `foo bar` / `^C` against a bare `foo bar` pairs the two `foo bar` lines under
`--policy-override 0:unordered`. each sibling of the left-hand file the fallback pairs is flagged
`diff_unreliable_region` at its path (here `[1]`, the left `foo bar`), at the top level and inside
blocks alike. under `unordered` and `keyed-stable` siblings pair in any order by definition, so
nothing there is flagged this way.

under `ordered`, siblings pair in two steps, the same at the top level and inside blocks:

1. siblings that are identical, with the same key and the same normalized lines, children included,
   pair first, in order: as many such pairs as keep both files' order.
2. in each gap between two such pairs, the siblings left on both sides pair on their key, in order,
   again as many as keep both files' order.

what is left in a gap is deleted or inserted. where several pairings keep as many identical pairs,
the one taken leaves the most siblings to pair on their key in the gaps, and where that ties too,
the one whose identical pairs hold the most lines, children included. pairings that still tie, such
as which of two `!` lines counts as added, are broken the same way whichever file comes first. so
an unchanged line keeps its partner when a changed line moves past it. with this IOS XE `a.cfg`, and a
`b.cfg` that has the ntp line first and names the route `Y`, the ntp lines pair first and the route
is left alone in its gap:

```text
ip route 10.0.0.0 255.0.0.0 192.0.2.1 name X
ntp server 192.0.2.1
```

```text
$ config-diff --dialect iosxe a.cfg b.cfg
--- a.cfg
+++ b.cfg
@@ delete 1 line(s) at key 0x0a50281822e7ed5f @@
- ip route 10.0.0.0 255.0.0.0 192.0.2.1 name X
@@ insert 1 line(s) at key 0x0a50281822e7ed5f @@
+ ip route 10.0.0.0 255.0.0.0 192.0.2.1 name Y
```

under `unordered` and `keyed-stable`, siblings pair as a set, in four steps, the same at the top
level and inside blocks. a sibling's identity is its key under `keyed-stable`, and its normalized
text, a block's header text, under `unordered`.

1. identical siblings pair first: a block with a block of its identity that has the same header and
   the same children in any order, and a leaf with a leaf of its identity and text.
2. the blocks left pair with the blocks left of their identity.
3. a block still unpaired pairs with a leaf left of its identity on the other side.
4. under `keyed-stable`, the leaves left and the lines of the blocks left are grouped by key, and
   each key's lines form one edit: a replace when both files have some, else a delete or an insert.
   under `unordered`, the leaves left are deleted or inserted, those with one text in one edit, and
   each block left is deleted or inserted whole.

in each step the first candidate in one file pairs with the first in the other, the second with the
second, and so on, so the pairs are the same whichever file comes first. a block pair compares its
headers, and its children by the rule of their own policy. edits are listed in key order, and as a
line's key carries its parent's, the same changes can be listed in another order inside a block than
at the top level. with the generic dialect, `t` with the children `t`, `t` and `x`, then a leaf `t`,
against a bare `t`, keeps the two `t` leaves paired and deletes the block, at any depth.

## policy overrides

`config-diff --policy-override PATH:POLICY` sets the policy for the children of one node and for
every level below them. PATH is the node's path in the left-hand file as `--json` prints it, joined
with dots: `1` is the second top-level node, `1.0` its first child. paths count every node,
comments and blank lines included. an empty PATH (`:unordered`) names the top level, so it covers
the whole file.

the flag may be repeated. each level takes the policy of the longest PATH that names it or one of
its ancestors (of the first flag, if that PATH is given twice), and `--order-policy` where none
does. under an `ordered` level, though, a run of siblings that do not pair is compared under the
policy of its first sibling's own path, so an override on a line with no children can change how the
run it starts is reported; like pairing under `unordered` and `keyed-stable`, this is not specified
yet.

with this `a.cfg`, and a `b.cfg` that swaps the interface's two lines, `ordered` reports the swap
and an override on `interface Ethernet1` (path `1`) ignores it:

```text
hostname r1
interface Ethernet1
 description uplink
 shutdown
```

```text
$ config-diff --dialect eos a.cfg b.cfg
--- a.cfg
+++ b.cfg
@@ delete 1 line(s) at key 0xb212372d72eef0ed @@
-  description uplink
@@ insert 1 line(s) at key 0xb212372d72eef0ed @@
+  description uplink
$ config-diff --dialect eos --policy-override 1:unordered a.cfg b.cfg
$ echo $?
0
```

## comparison view

each comparable line carries:

- normalized text (for matching)
- original text (for reporting)
- `content_key` (semantic hash key)
- `occurrence_key` (hash of `content_key` and the line's ordinal among the document's lines that
  share it, which tells duplicate lines apart)
- `Path` (node path)
- `Span` (line + byte offsets)
- trivia classification
- optional dialect-provided `key_hint` used for keyed-stable matching when available

both keys are hashes that can change between releases, so compare them only between outputs of the
same version.

the engine compares siblings by four identities, all taken from these fields:

- key: the `content_key` of a sibling's first line, a block's header. siblings pair on it under
  `ordered` and `keyed-stable`, and `keyed-stable` groups lines by it.
- text: a hash of a line's normalized text, a block's of its header. siblings pair on it under
  `unordered`, and `unordered` groups lines by it.
- contents: the depth and normalized text of each of a sibling's lines, children included, in
  order. two siblings of one identity with the same contents are identical under `ordered`, and two
  leaves are under `unordered` and `keyed-stable`.
- tree: a block's header text and the trees of its children, in any order. two blocks of one
  identity with the same tree are identical under `unordered` and `keyed-stable`.

`occurrence_key` pairs nothing: it labels lines and edits in the output, and inside an `unordered`
or `keyed-stable` edit, lines that share a `content_key` are listed in its order.

## edits

`Diff.edits` holds grouped edit-script operations:

- `Insert`
- `Delete`
- `Replace`

every edit includes both-side anchors where available:

- `left_anchor { path, span }`: the first left-side line the edit deletes or replaces. an `Insert`
  has none.
- `right_anchor { path, span }`: the first right-side line the edit inserts or replaces with. a
  `Delete` has none.

an `Insert` also carries `context_path`, the left-side path of the node its first line goes under:
the header of the left-side block its lines go into, the left-side line they become the first
children of, or `[]` at the top level. it is `null` when that node is a block only the right side
has, whose own `Insert` in the same diff adds it: the lines go with that block.

changed lines also carry path/span references for diagnostics.

each edit also carries the `occurrence_key` of its first line: `at_key` on `Insert` and `Delete`,
`old_at_key` and `new_at_key` (of the first old and the first new line) on `Replace`. the unified
report prints them as `at key 0x…`. like the keys above they can change between releases.

## findings

`Diff.findings` and the plan's `findings` carry explicit uncertainty/warning signals with stable
codes. each has a `code`, a `level` (`warning` or `info`), a `message` and, where it has them, a
`path` and a `span`.

- `ambiguous_key_match` (diff.json): a left-hand sibling, at any depth, that the engine paired with
  one of several candidates sharing its key that would give different edits (see order policy).
- `unknown_unparsed_construct` (diff.json): a parse finding, below.
- `diff_unreliable_region` (diff.json and plan.json): in diff.json, a left-hand sibling of an
  `ordered` level, at any depth, that the fallback paired after the in-order rule left it unpaired
  (see order policy), or a block nested too deep to compare line by line (see plan output).
  plan.json repeats the second kind where its lines differ.
- `missing_anchor` (plan.json): an edit the plan cannot place in the left-hand file, which gets no
  action.

`netform_ir` records the lines it could not parse with certainty. each such parse finding reaches
diff.json as an `unknown_unparsed_construct` warning that names its code in the message, such as
`left parse uncertainty [orphan-indentation]: …`. the codes:

- `orphan-indentation`: an indented line with no block open above it, kept as a top-level line.
- `mixed-leading-whitespace`: indentation that mixes spaces and tabs, so the nesting may be wrong.
- `unterminated-literal-region`: a banner, or a FortiOS or Junos quoted value spanning lines, that
  never closes; the lines after it are parsed as configuration.
- `unterminated-comment-region`: a Junos `/*` comment that never closes; the lines after it are
  parsed as configuration.

## diff.json

`config-diff --json` writes the `Diff` as json. its top-level keys:

- `normalization_steps`: the steps applied, in order.
- `order_policy`: the `default` policy and the `overrides`, each a `context_prefix` (the PATH as a
  list) and a `policy`.
- `has_changes`: whether there is an edit, or a block nested too deep to compare line by line
  differs. `config-diff` exits 1 when it is true, unless `--no-exit-code` is given.
- `edits`: as above.
- `stats`: the number of `inserts`, `deletes` and `replaces`, and of the lines in them
  (`inserted_lines`, `deleted_lines`, `replaced_old_lines`, `replaced_new_lines`).
- `findings`: as above.

for the override example:

```text
$ config-diff --dialect eos --json --policy-override 1:unordered a.cfg b.cfg | jq -c 'keys_unsorted, .order_policy'
["normalization_steps","order_policy","has_changes","edits","stats","findings"]
{"default":"ordered","overrides":[{"context_prefix":[1],"policy":"unordered"}]}
```

## plan output

`build_plan(&diff)` emits transport-neutral `Plan` actions:

- `replace_block`
- `apply_line_edits_under_context`

plan.json holds `version`, the plan format's version (`"v1"`), then `actions` and `findings`.

every path in a plan names a node of the original left-hand document, the one the plan is applied
to, so `config-diff --plan-json a.cfg b.cfg` plans the changes that turn `a.cfg` into `b.cfg`.
actions do not shift each other's paths: resolve each one against the left-hand document as it was
before the first action. `replace_block.target_path` names the left-side node to replace, its
subtree included, `target_span` is the span of that node's first line, and `intended_lines` are the
lines that replace it, subtree included, as the right-hand file writes them.
`apply_line_edits_under_context.context_path` names the left-side block whose children the line
edits change, a left-side line whose first children they insert, or `[]` for the top level. an
`Insert`'s lines are planned under its own `context_path`.

line edits carry no paths: a delete picks a child of its context by its text. actions come deepest
first, so everything planned inside a block is applied before its parent's deletes pick among that
block and its siblings. apply them in order.

an action's line edits are its deletes, then its replaces, then its inserts. a block that is
removed or added is planned whole under its parent: its header, then its lines in document order.
an inserted line that cannot be placed under a left-side context is reported as a `missing_anchor`
finding instead of an action. lines nested under 127 or more blocks are compared as a whole, not
line by line, so a change among them has no action: each block whose such lines differ is reported
as a `diff_unreliable_region` finding instead, at its left-side path, or with no path when only the
right-hand document has it.

## schemas

`schemas/` holds a json schema for each file netform writes or reads. they refer to each other by
`$id`, so load them all before validating.

- `diff.schema.json`: diff.json, what `--json` writes.
- `plan.schema.json`: plan.json, what `--plan-json` writes.
- `order-policy.schema.json`: the `order_policy` object in diff.json and in a fixture.
- `normalization-pipeline.schema.json`: the `normalization_steps` list in diff.json and in a
  fixture.
- `fixture.schema.json`: a replay fixture in `fixtures/`.

## cli output

the `config-diff` binary is provided by `netform_cli`.

`config-diff a.cfg b.cfg` prints a unified diff report (`--format markdown` for markdown).
`config-diff --json a.cfg b.cfg` prints `diff.json`.
`config-diff --plan-json a.cfg b.cfg` prints `plan.json`.
`config-diff --dialect auto|generic|eos|fortios|iosxe|iosxr|junos|nxos ...` selects the parser profile (default: auto-detected).
`config-diff --order-policy ordered|unordered|keyed-stable ...` controls line ordering semantics.
`config-diff --policy-override PATH:POLICY ...` overrides it under one node.
`config-diff --ignore-comments --ignore-blank-lines --normalize-whitespace --trim-trailing-whitespace --normalize-leading-whitespace ...` enables normalization steps.
