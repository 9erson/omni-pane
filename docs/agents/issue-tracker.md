# Issue tracker

Issues live on GitHub at `9erson/omni-pane`, managed with the `gh` CLI. GitHub is the source of truth for issue state, labels and relationships.

## Operations

List issues by label (the grooming/triage entry point):

```bash
gh issue list --state open --label <label> --json number,title,labels
```

Read one issue with its full body and comments:

```bash
gh issue view <n> --json number,title,state,labels,body,comments
```

Edit an issue in place (groom rewrites `triage` issues into specs this way, keeping the number):

```bash
gh issue edit <n> --title "<title>" --body "<body>"
```

Labels:

```bash
gh issue edit <n> --add-label <label>
gh issue edit <n> --remove-label <label>
gh label list --limit 100 --json name,description,color
gh label create <name> --description "<desc>" --color <hex>   # never with --force
```

Comments:

```bash
gh issue comment <n> --body "<text>"
```

Close and reopen:

```bash
gh issue close <n>
gh issue reopen <n>
```

## Native relationships

Use GitHub's native issue relationships, set with issue numbers (not database ids). Create blockers first so their numbers exist, and set the link in the create call where possible:

- Sub-issue of a parent spec: `gh issue create --parent <spec> ...`; for an existing child, `gh issue edit <child> --parent <spec>`.
- Blocked-by edge: `--blocked-by <n>,<n>` on create; for an existing ticket, `gh issue edit <child> --add-blocked-by <n>`.

## Verification

Agents verify link state with these fields before reporting success:

```bash
gh issue view <n> --json labels,subIssues          # parent spec
gh issue view <n> --json labels,parent,blockedBy   # slice ticket
```
