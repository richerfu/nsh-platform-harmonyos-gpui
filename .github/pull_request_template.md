<!-- Link an issue with "Closes #123" when applicable. Write the PR in English. -->

## Description

What problem does this solve? Explain the approach and any differences from NSH's other backends.

## Screenshot

<!-- For visible changes, include the device and before/after images. -->

| Device and API | Before | After |
| --- | --- | --- |
| | | |

## Public API

<!-- List each added, changed or removed Rust item, ArkTS export, CLI command or flag and nsh.json key with its signature and purpose. Remove when empty. -->

## Breaking Changes

<!-- Show how existing callers must change. Remove when empty. -->

```diff
- old usage
+ new usage
```

## How to Test

Include reproducible commands, the SDK, the device or emulator and the results. Identify anything still unverified.

## Checklist

- [ ] I followed [CONTRIBUTING](../CONTRIBUTING.md) and limited this PR to one problem.
- [ ] The title follows `<area>: <Imperative sentence>`.
- [ ] I reviewed all changes, including any AI-generated code.
- [ ] Host tests, rustfmt and Clippy pass, including the OHOS feature checks.
- [ ] I regenerated N-API declarations if the bridge changed.
- [ ] I ran affected platform behavior on a device or emulator and recorded the results.
