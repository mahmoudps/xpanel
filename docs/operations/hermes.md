# Local Hermes activation and recovery

The optional model runs on the same host as xWHM. The default installation grants
no actions and starts no inference service. Root must provision and activate the
add-on separately. Review the [runtime requirements](../../addons/hermes/README.md)
and [operations catalogue](../OPERATIONS.md#xpanel-ops-assistant) first.

## Provision the private runtime

1. Use the worker, activation tool and service template from the API revision. Place
   them directly under `/usr/local/lib/xpanel-hermes`, together with `model.gguf`,
   `llama-server`, its libraries in `lib/` and the prepared `venv/bin/python`.
   Place the dynamic `libggml-cpu-*.so` backends beside `llama-server` for
   CPU discovery. The loader search path alone does not register them.
   The environment must import `run_agent.AIAgent` in isolated mode. The service
   identity needs read and execute access. The API user must be able to read
   `activate.py` for the local probe. Keep the tree and its ancestors owned by
   root and unwritable by group and others. The installer never downloads code.
2. Verify artifact provenance, digests and CPU compatibility separately. Reserve
   memory for the panel and existing workloads. The service caps the worker and
   model together at 3 GiB and 150% CPU. A model that exceeds the limit or the
   request deadline will be unavailable. The caps alone do not guarantee capacity.
3. Use a maintenance window. Activation and retirement both restart the API.
   Check for existing grants and policies first. A previously saved policy can
   resume when a grant returns. Suspend unwanted operations in xWHM before enabling
   the corresponding grant. Keep an independent administrative session for recovery.

### Check the native runtime on Enterprise Linux

Run the model executable as an unprivileged user with the unit's library
path on the target distribution before activation. A host can provide the
required glibc and still lack a C++ symbol. For example, an engine that
requires `GLIBCXX_3.4.30` needs a compatible `libstdc++.so.6`. Use a build
for that host or provision a verified, compatible library and its notices
in the add-on's private `lib/` directory. Leave the host loader and its
system libraries unchanged.

```sh
base=/usr/local/lib/xpanel-hermes
runuser -u xpanel -- env -i LD_LIBRARY_PATH="$base/lib" "$base/llama-server" --version
readlink -f "$base/venv/bin/python"
matchpathcon "$base/python/bin/python3.14" "$base/llama-server"
```

Check the resolved interpreter path for the installed build. On an enforcing
host, executables under a library directory can inherit `lib_t`. A process
left in the service manager's domain can fail to connect even to its own
private loopback listener. Check the site's normal service executable type
and existing local mappings before registering any new file contexts.
The following example assumes the resolved interpreter shown above, no
existing local mappings for these paths, and the standard `bin_t` service
executable type. Back up the local context configuration first.

```sh
semanage fcontext -a -f f -t bin_t '/usr/local/lib/xpanel-hermes/python/bin/python3\.14'
semanage fcontext -a -f f -t bin_t '/usr/local/lib/xpanel-hermes/llama-server'
restorecon "$base/python/bin/python3.14" "$base/llama-server"
matchpathcon -V "$base/python/bin/python3.14" "$base/llama-server"
```

Keep the model and libraries at their original labels. Verify the process
domain, unit restrictions, socket ownership, private network, and a real
turn with synthetic data. A health response does not test inference.
If retiring the installation, remove only mappings that were created for
it with `semanage fcontext -d -f f` and the same exact expressions, then
run `restorecon` on those files if retained.

## Activate a reviewed scope

Run the following as root only after reviewing the three named grants. Replace the
list with the exact permissions approved for this installation. The local system
Python runs the installer. The dedicated environment runs inference.

```sh
/usr/bin/python3 -I -B /usr/local/lib/xpanel-hermes/activate.py enable --actions linux-health,analyze-logs,hermes-review
/usr/bin/python3 -I -B /usr/local/lib/xpanel-hermes/activate.py status
```

Activation creates the non-login `xpanel-hermes` system account if absent. Its
only group is `xpanel`. The API runs as the distinct `xpanel` user. The worker
has a private network namespace and connects to llama.cpp at `127.0.0.1:8080`
inside that namespace. The only application endpoint shared with the host is
`/run/xpanel-hermes/agent.sock`. The directory mode is 0750 and the socket mode
is 0660. Both sides check peer credentials.

The worker receives a private read-only filesystem at `/run` with its socket
directory bound back in. This hides the host system bus, system manager and
panel sockets without mounting over individual socket nodes. Such mounts can
fail at service start with `226/NAMESPACE` on enforcing hosts. Check the
worker's mount namespace and probe the endpoint as the API user. Keep SELinux
enforcing. Use the retirement procedure before replacing an installed unit.

The installer refuses existing integration files. It installs the worker unit,
checks the effective service identity and isolation, starts the worker and
probes readiness as the API user. It then activates the API drop-in. The
drop-in requests the service at boot and reads just the two Ops flags from
`/etc/xpanel/hermes-actions.env`. It leaves the managed application and existing
API environment files untouched. Rust validates all grant names. An unknown
name disables the entire grant list.

Verify API readiness and open **Server health → xPanel Ops Assistant** as a direct
root operator. Check the actual grants, policy revisions, history and pending
reviews. The status command checks the two services and local health response.
A ready model can still fail an inference or decline to choose an operation.
Request a review, verify the impact, and check its result in **History**.
Verify any host effect through its native workspace.

## Schedule reviews

Set `hermes-review` to **Automatic** to request periodic inference. Grant and
configure each source and action independently. The timer evaluates eligible
observations first, then the model, then remaining conditional rules. Reviews
have a minimum interval of 15 minutes. A pending review or unresolved outcome
can block another attempt. The displayed eligibility time is a lower bound.

The model receives the health summary and recent numeric observations from
completed, authorized checks at their current policy revision. A timer uses
observations delegated by its own granting operator. The source count excludes
the summary. Observations expire after five minutes. Traffic samples expire
after 90 seconds. Missing or partial log coverage cannot contribute complete
source totals. Raw journal entries, account names, addresses and service
credentials stay outside the model request.

The model receives eligible action names with their effects. It can select
one index or none. The API rechecks consent, cooldowns and trigger evidence.
An unattended review can refer a browser-only action for manual review.
Conditional proposals require their own scheduled approval grant from the
same operator. Only actions separately authorized for automatic execution
can run without approval. Local monitoring and independent rules continue
if the worker is unavailable. An uncertain host result still requires review.

## Disable and recover

Set the model and any unwanted actions to **Denied** first. Disabling only the
policy leaves the model resident. Stop the integration with the installed tool
before replacing the runtime or changing the startup grants.

```sh
/usr/bin/python3 -I -B /usr/local/lib/xpanel-hermes/activate.py disable
```

The tool checks the files it owns, moves them intact to a root-only
`/etc/xpanel/hermes-retired-*` directory, reloads systemd, restarts the API
with its prior configuration and stops the worker. It keeps the user, runtime
and operating journal. After a failed activation it attempts to retire the
new files and restore the prior API configuration. Verify the effective units,
API, listener health and grants after any failure. A modified integration or
failed service-manager operation requires independent recovery.
