# Sign-in and password forms

The sign-in page uses the listener reported by `/api/auth/context`. The heading identifies xPanel, xWHM or xMail even when the host supplies a custom brand. xPanel accepts hosting and team logins. xWHM prompts for an administrator or reseller account. xMail asks for the full mailbox address and offers the email keyboard. Configured external providers appear on xPanel and xWHM only. The server controls which languages are available.

## Using the keyboard

The account password form is available to the hosting owner and to interactive xWHM administrators
and resellers. Team and impersonation sessions cannot open it. Use the separate mailbox security
page for xMail credentials. The API checks the session and current password on submission.

Tab moves through the credentials, the password visibility button and the submit button. Press Enter or Space on the visibility button to reveal the password. Escape hides it. Moving focus outside the password and its button or disabling the field during submission also hides it.

Submitting an incomplete form focuses its first invalid field. A field error appears below the input, is associated with it for assistive technology and clears when corrected. A server rejection focuses the error message and clears the password. An interrupted submission can have an unknown outcome. The page shows that warning without retrying the request.

A second-factor challenge starts with the authenticator code. Changing to recovery mode clears the code and focuses the recovery field. Going back preserves the login name and clears the password. The team setup and account password forms check the new password and its confirmation before submission. A required password change opens on its own. A voluntary change stays inside the signed-in workspace. Changing the account password successfully signs the user out.

## Offline browser check

After building the current UI, run `node tests/ui/sign-in-interface.mjs` from the repository root with Playwright Chromium installed. The test serves the packaged assets through intercepted requests and uses synthetic responses. It measures horizontal overflow, vertical scroll, control size, spacing and axe findings at 320, 390 and 1280 pixels in English and Arabic, using both color themes on all three listeners. It also checks keyboard behavior, inline feedback, rejected attempts, the second-factor prompt and password setup. The separate browser acceptance suite exercises real authentication against the disposable Rust fixture.
