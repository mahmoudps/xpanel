# Sign-in and password forms

The sign-in page uses the listener reported by `/api/auth/context`. The heading identifies xPanel, xWHM or xMail even when the host supplies a custom brand. xPanel accepts hosting and team logins. xWHM prompts for an administrator or reseller account. xMail asks for the full mailbox address and offers the email keyboard. Configured external providers appear on xPanel and xWHM only. The server controls which languages are available.

## Using the keyboard

The account password form is available to the hosting owner and to interactive xWHM administrators
and resellers. Team and impersonation sessions cannot open it. Use the separate mailbox security
page for xMail credentials. The API checks the session and current password on submission.

Tab moves through the credentials, the password visibility button and the submit button. Press Enter or Space on the visibility button to reveal the password. Escape hides it. Moving focus outside the password and its button or disabling the field during submission also hides it.

Submitting an incomplete form focuses its first invalid field. A field error appears below the input, is associated with it for assistive technology and clears when corrected. A server rejection focuses the error message and clears the password. An interrupted submission can have an unknown outcome. The page shows that warning without retrying the request.

A second-factor challenge starts with the authenticator code. Changing to recovery mode clears the code and focuses the recovery field. Going back preserves the login name and clears the password. The team setup and account password forms check the new password and its confirmation before submission. A required password change opens on its own. A voluntary change stays inside the signed-in workspace. Changing the account password successfully signs the user out.

## External identities

xWHM > Security > Sign-in security > External sign-in lists the OpenID Connect providers. Register the redirect addresses shown in the form at the provider, then save its issuer, client ID and client secret. The panel reads the provider's description before it saves a new issuer.

A provider button on the sign-in page works only for a user who linked that identity first: xPanel under Security > Two-factor & sessions > Linked identities, or xWHM > My preferences. Linking needs the current password and ends on the same page. The panel never matches a user by e-mail, and an enrolled second factor is still asked. A user can unlink an identity at any time, and root can unlink any identity from the sign-in security page.

## Passkeys

A user adds up to 16 passkeys: in xWHM under My preferences, in xPanel under Security > Two-factor & sessions > Passkeys, in xMail under Password & security > Passkeys. Adding one asks for the current password, and for the second factor where the user has one. The sign-in page then offers **Sign in with a passkey**, and the device tells whose it is, so no name is typed. The device checks its user each time, so a passkey stands for the password and the second factor together. It also opens the root terminal in place of both.

A passkey belongs to the name the panel is open under, over HTTPS. On a panel reached by its IP address the button is not offered, and after a change of the panel's name each user adds a passkey for the new one.

The password always keeps working and is the way back when a device is lost: sign in with it and remove the passkey. The administrator removes anybody's passkey under Sign-in security > Passkeys (`xwhmapi passkey list`, `xwhmapi passkey remove <id>`). Every change of the password, by the user or by the administrator, ends the passkeys of that user.

## Security questions

Security questions are off by default. xWHM > Security > Sign-in security > "Require security questions on unverified IP addresses" turns them on for the whole server (`PUT /api/server/sec/security-questions`). A user saves two to five questions in xPanel under Security > Two-factor & sessions > Security questions, and an administrator or reseller under xWHM > My preferences. A change needs the current password. Only Argon2id hashes of the answers are stored, compared without regard to case or repeated spaces, and no page shows them again.

While the setting is on, a sign-in with the right password from an address that is not in the user's verified list is refused with `401`, `securityQuestionsRequired: true` and the questions. The page asks them and repeats the sign-in with `securityAnswers`, in the order of the questions. Correct answers verify the address. A wrong answer counts toward the sign-in lockout, for the user and for the address, like a wrong password. Users with an enrolled authenticator are asked for its code instead. Users without saved questions sign in as before, and an unreadable saved setting keeps the questions on. An address the API cannot determine is treated as unverified.

A user who lost the answers needs a direct root session: xWHM > Security > Sign-in security > "Clear a user's security questions" (`POST /api/server/sec/security-questions/reset`). Root who lost them uses the [root password request file](../OPERATIONS.md), which clears the questions of root as well.

## Offline browser check

`node tests/ui/passkeys.mjs` adds, uses and removes a passkey on each surface with the browser's virtual device.

After building the current UI, run `node tests/ui/sign-in-interface.mjs` from the repository root with Playwright Chromium installed. The test serves the packaged assets through intercepted requests and uses synthetic responses. It measures horizontal overflow, vertical scroll, control size, spacing and axe findings at 320, 390 and 1280 pixels in English and Arabic, using both color themes on all three listeners. It also checks keyboard behavior, inline feedback, rejected attempts, the second-factor prompt and password setup. The separate browser acceptance suite exercises real authentication against the disposable Rust fixture.
