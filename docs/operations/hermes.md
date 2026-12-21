# Hermes

Hermes reviews the server's measurements through the AI provider you connect and can choose one
permitted action. No model runs on the server. The scheduled and conditional rules of the
[Ops Assistant](../OPERATIONS.md#xpanel-ops-assistant) work without it.

## Set it up

1. Grant the actions. In the source of the installed version, run as root:

   ```sh
   install -D -o root -g root -m 0755 addons/hermes/activate.py /usr/local/lib/xpanel-hermes/activate.py
   /usr/bin/python3 -I -B /usr/local/lib/xpanel-hermes/activate.py enable
   ```

   **Without options this grants every action the release supports and lets them run
   automatically.** The [options](../../addons/hermes/README.md) narrow the list or keep new grants
   on approval. The API restarts once.

   A server that ran the former local model still has its worker. Run `disable` with the tool that is
   installed there before you replace the file, then `enable` with the new one.
2. Open **Server → Server assistant → Settings** in xWHM, choose the provider, paste its API key and
   turn it on. The key is stored on the server only and is never shown again. Set the daily budget
   there. DeepSeek, Anthropic, OpenAI and Gemini are supported.
3. Open **Server health → xPanel Ops Assistant**. The Hermes card shows **AI provider connected** and
   the model. Select **Review now** for the first review and read it in the card and in **History**.

## What it does

A granted `hermes-review` on **Automatic** asks for a review at most every 15 minutes, within the
provider's daily budget. The timer evaluates eligible observations first, then the review, then the
remaining conditional rules. A pending review or an unresolved outcome can block another attempt.

The provider receives the health summary and recent numeric observations from completed, authorized
checks at their current policy revision. Observations expire after five minutes and traffic samples
after 90 seconds. Raw journal entries, account names, addresses and credentials stay on the server.

The answer is a short text and one offered action or none. The API checks the action again: its
policy, its cooldown and its trigger. An unattended review cannot start an action that needs your
session, and network changes still return by themselves unless you select **Confirm connectivity**
within 120 seconds. See the [network safeguards](../OPERATIONS.md#network-and-recovery-safeguards).

## Choose how much it may do

In **Modules and policies**, **Autonomy** applies to every granted action. The
[autonomy table](../OPERATIONS.md#choose-the-level-of-autonomy) describes each profile. For an
exception, open **Individual policies** and change one action:

| Policy | What Hermes can do with the action |
|---|---|
| Automatic | Run it when its conditions hold. |
| Approval | Put it in **Approvals** for you. |
| Suggest only | Recommend it in **History**. Nothing runs or waits. |
| Denied | Not choose it. |

Setting `hermes-review` itself to **Suggest only** or **Denied** stops the reviews and the requests
to the provider.

## When there is no review

| Card or History | Cause and next step |
|---|---|
| No AI provider | No enabled provider or no key. Select **Connect a provider**. |
| The daily budget was used | Raise the budget in **Server assistant** or wait for the next UTC day. |
| The provider refused the request | Check the key and the balance of the provider account. |
| The provider could not be reached | Check outgoing HTTPS from the server. |
| The provider's answer could not be used | Nothing ran. The next review asks again. |

## Take the actions back

```sh
/usr/bin/python3 -I -B /usr/local/lib/xpanel-hermes/activate.py disable
```

The tool moves its two files to a root-only `/etc/xpanel/hermes-retired-*` folder and restarts the
API. Policies and history stay and apply again when a grant returns, so deny an action first if it
must stay off. To stop only the AI part, turn off the provider in **Server assistant**.
