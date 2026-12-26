//! Google Reader-styled single-user login page template.

use maud::{DOCTYPE, Html, html};

use super::layout::document_head;

/// Renders the standalone sign-in page with an optional authentication error banner.
#[must_use]
pub fn render(next: &str, error: Option<&str>) -> Html {
    html! {
        (DOCTYPE)
        html lang="en" {
            (document_head("Sign in", None))
            body.auth-body {
                main.auth-card {
                    div.auth-brand {
                        img.auth-logo src="/assets/logo.svg" alt="ferss logo" width="72" height="72";
                        h1 { "ferss" }
                    }
                    p.auth-subtitle { "Enter your password to continue." }

                    @if let Some(message) = error {
                        div.form-error role="alert" { (message) }
                    }

                    form.stack-form action="/login" method="post" {
                        input type="hidden" name="next" value=(next);
                        div.field-row {
                            label.field-label for="login-password" { "Password" }
                            input #login-password.input
                                type="password"
                                name="password"
                                autocomplete="current-password"
                                autofocus
                                required;
                        }
                        button.btn.btn-primary.auth-submit type="submit" { "Sign in" }
                    }
                }
            }
        }
    }
}
