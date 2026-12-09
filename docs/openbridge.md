# OpenBridge in SkillDock

SkillDock uses [OpenBridge 2.0.0](https://github.com/Ocean-Industries-Concept-Lab/openbridge-webcomponents/releases/tag/v2.0.0) as the reference for its native desktop interface. The component sizes, state roles, and Bright, Day, Dusk, and Night colors come from that release's design tokens. The [OpenBridge developer resources](https://www.openbridge.no/develop) link to the component reference and application demo.

| SkillDock | OpenBridge reference | What to verify |
| --- | --- | --- |
| Toolbar, palette controls, and status area | Top bar, flat and raised buttons, global surface | Global actions remain reachable as the window narrows. Status and errors have readable labels. |
| Skill library and migration source lists | Navigation item and checkbox item | Click the indicator, title, or unused space to toggle once. Tab to a row and press Space to toggle. The version action in a migration row operates independently. |
| Skill details and Markdown | Tab row, section typography, background and divider roles | Tab enters the active tab. Left and Right move within the tabs and Enter or Space opens a tab. Readers can navigate the Markdown headings and text. |
| Package file tree | Navigation item, selection and focus roles | Arrow keys move through files and expand or collapse folders. Enter or Space opens a file or toggles a folder. |
| Search, editor, and add-folder form | Input field, input border and focus roles | Fields have accessible names. Verify typing, caret and selection reading, validation, and user-selectable folder paths. |
| Deploy, migrate, delete, and restore | Normal and raised actions, warning roles, progress bar | Confirmations show the affected skills and paths. Disabled actions, current progress, and errors are exposed to assistive technology. |

File-tree rows are 34 logical pixels high. Other interactive rows and buttons use the regular 48 logical-pixel minimum target. The visual button and checkbox are 32 and 24 pixels respectively. The app uses Noto Sans with Noto Sans CJK SC for Chinese glyphs. The Dusk field border uses a slightly lighter neutral so it reaches 3:1 against the input surface. [WCAG 2.1](https://www.w3.org/TR/WCAG21/) specifies 4.5:1 for regular text and 3:1 for the visual boundaries of interactive controls.

## Verify the native desktop

- Open at 1120 × 760 and 780 × 530. Change the language and cycle through all four palettes. Check that controls remain reachable and that the active palette and tab are visible.
- Exercise the library, tool filter, and migration selection with the mouse, Tab, Shift+Tab, and Space. Verify that filtering the list preserves checked items and reports hidden selections.
- With Orca running in the graphical session, traverse the toolbar, library, details, and confirmation pages. Verify that Orca receives focus changes, names and checked states, the expanded folders and selected file, the search and Markdown text, and progress or notice updates. Use the native keyboard or Orca's activate command to operate the same controls.
- While the desktop is open, run `skilldock install <directory>` in the same environment. Verify that the new skill appears after the next idle scan, or immediately after **Rescan**, and remains available for later deployment.
