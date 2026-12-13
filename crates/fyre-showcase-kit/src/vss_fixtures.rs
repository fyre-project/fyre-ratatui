//! Authentic `text/ratatui+vss` stylesheets served by the Fyre Ratatui Showcase host.

/// Design token stylesheet imported via `@import url("/styles/tokens.vss");`.
pub const TOKENS_VSS: &str = r#"/* Fyre Ratatui Design Tokens (text/ratatui+vss) */
:root {
    --accent: #38bdf8;
    --accent-2: #a78bfa;
    --success: #4ade80;
    --warning: #fbbf24;
    --danger: #f87171;
    --fg-primary: #e2e8f0;
    --fg-muted: #94a3b8;
    --border-muted: #475569;
    --surface-card: #1e293b;
    --card-pad: 1;
}

@media (color-scheme: light) {
    :root {
        --accent: #0284c7;
        --accent-2: #7c3aed;
        --success: #16a34a;
        --warning: #d97706;
        --danger: #dc2626;
        --fg-primary: #0f172a;
        --fg-muted: #475569;
        --border-muted: #94a3b8;
        --surface-card: #e2e8f0;
    }
}

@media (max-cols: 89) {
    :root {
        --card-pad: 0;
    }
}
"#;

/// Primary Ratatui component stylesheet demonstrating `@import`, `@layer`, `@media`,
/// `@supports`, `&` CSS nesting, `var()`, and `attr()`.
pub const RATATUI_VSS: &str = r#"/* Fyre Ratatui Component Stylesheet (text/ratatui+vss) */
@import url("/styles/tokens.vss");

@layer base, components, utilities;

@layer base {
    Heading {
        fg(var(--accent));
        bold();
    }

    Text.muted {
        fg(var(--fg-muted));
    }

    Text.accent {
        fg(var(--accent));
        bold();
    }

    Text.success {
        fg(var(--success));
        bold();
    }

    Text.warning {
        fg(var(--warning));
        bold();
    }

    Text.danger {
        fg(var(--danger));
        bold();
    }

    Block {
        border(rounded);
        border_fg(var(--border-muted));
    }
}

@layer components {
    Block.hero {
        border(double);
        border_fg(var(--accent));
        padding(horizontal=2, vertical=0);
    }

    Block.card {
        border(rounded);
        border_fg(var(--border-muted));
        padding(horizontal=1, vertical=0);

        &.accent {
            border_fg(var(--accent));
        }

        &.success {
            border_fg(var(--success));
        }

        &.warning {
            border_fg(var(--warning));
        }

        &.danger {
            border_fg(var(--danger));
        }

        &.compact {
            padding(0);
            border(plain);
        }

        &.highlighted {
            border(double);
            border_fg(var(--warning));
            bg(var(--surface-card));
        }

        & > Heading {
            fg(var(--accent-2));
        }
    }

    Block.attr-demo {
        border(rounded);
        border_fg(attr(data-accent, #38bdf8));
        fg(var(--fg-primary));
    }

    @supports element(Canvas) and (border(rounded)) {
        Block.supports-card {
            border(rounded);
            border_fg(var(--success));
        }
    }

    @media (min-cols: 90) {
        Block.responsive-card {
            padding(horizontal=2, vertical=0);
            border_fg(var(--accent));
        }
    }

    @media (max-cols: 89) {
        Block.responsive-card {
            padding(horizontal=1, vertical=0);
            border_fg(var(--accent-2));
        }
    }
}

@layer utilities {
    .vss-bold {
        bold();
    }

    .vss-italic {
        italic();
    }
}
"#;
