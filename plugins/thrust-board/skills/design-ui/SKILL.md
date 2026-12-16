---
name: design-ui
description: Use before designing or reshaping a user interface (a screen, page, component, form, dialog or flow), when planning UI tasks for the Thrust board or starting one as a worker. Covers states, accessibility, responsive layout, design tokens and a visual check, then turns the design into board tasks with EARS criteria and an ADR.
---

# Design: UI

Load this before you decide how a screen or component looks and behaves. The output is a short design note (in the plan's `request` and `constraints`, or a `task note` on your own task), board tasks with runnable criteria, and an ADR for the choice that is hardest to undo.

Reuse what the repo has first: its component library, tokens, layout primitives and test setup. A new pattern needs a reason in the ADR.

## Checklist

1. **Screens and flow.** List each screen or component, how the user gets there and where each action goes. One sentence each.
2. **States.** For every view: loading, empty, error (with a retry or a next step), partial data, success and disabled. Name what the user sees in each; a missing state is the most common UI bug.
3. **Data.** Where each field comes from, what is fetched when, and what happens on a slow or failed request. The data shape is a contract: if another task produces it, it is written first.
4. **Accessibility.** Keyboard order and focus (including after a dialog closes or a route changes), visible focus, labels for inputs and icon buttons, contrast at least 4.5:1 for text, no meaning carried by color alone, reduced motion respected.
5. **Responsive.** The narrowest and widest layouts you support, what reflows or hides, touch targets at least 44 px, long text and long words (truncate or wrap, never overflow).
6. **Design tokens.** Colors, spacing, type and radii come from the repo's tokens or theme; no one-off values. Dark mode if the repo has it.
7. **Text.** Labels, errors and empty-state copy written now, short and specific. Errors say what happened and what to do.
8. **Visual check.** Plan how the result is seen: a browser tool (Playwright or the repo's own) opens the page at the narrow and wide sizes, in each state, and a screenshot or snapshot test keeps it.

## Into board tasks

- **Contract first.** A first-wave task writes the shared props, data types or API client signatures and lists them in `interfaces.produces`. Component tasks consume them verbatim and depend on it.
- **Disjoint scopes.** One task per component or screen, each with its own files: the component, its styles and its tests. Shared tokens or theme files belong to one task only.
- **Criteria with test commands.** Each state and each a11y rule you care about is a criterion whose `test` is a command: a component test, an accessibility check (for example axe in the test runner) or a browser test at two viewport sizes. `manual: true` only for a judgment no command can make, such as "matches the mock".
- **Small UI work stays one task.** A single component with its states does not need a board.

## Decide or raise

Decide yourself and record `task note <id> "ADR: <what> | why: <why> | cost if wrong: <cost>"` for anything local and reversible: layout, component split, naming, copy, which existing component to reuse.

Raise with `thrust decision raise` only when the choice is one-way or crosses tasks: a new UI framework or component library, a change to shared design tokens, a public route or URL scheme, or dropping a supported browser or screen size. Give options and a default.

## Template: EARS criteria

Copy and fill one line per behavior; each becomes a task criterion with a `test` command.

    WHEN the list request is in flight THE SYSTEM SHALL show a loading state and keep the page layout stable.
    WHEN the list request fails THE SYSTEM SHALL show an error with a retry action.
    WHEN the list has no items THE SYSTEM SHALL show an empty state that says how to add one.
    WHEN a dialog closes THE SYSTEM SHALL return focus to the control that opened it.
    WHILE the viewport is narrower than 600 px THE SYSTEM SHALL show one column with no horizontal scroll.
    THE SYSTEM SHALL label every input and icon button for assistive technology.

## Template: ADR

    ADR: <title of the UI decision>
    Status: proposed | accepted
    Context: the screen, its users, the constraint that forces a choice.
    Options: A (trade-off), B (trade-off), C (trade-off).
    Decision: the option chosen, in one sentence.
    Consequences: what gets easier, what gets harder, how to change it later.
    Checks: the criteria (by id) that prove the decision holds.
