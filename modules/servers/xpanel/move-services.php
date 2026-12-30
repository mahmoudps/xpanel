<?php

/**
 * Hands the services of a server that was moved to xPanel over to the xPanel module, after their
 * accounts came over. It changes the product and the server of each service and nothing else, and
 * calls no module function: no account is created, suspended or ended. Without --apply it only says
 * what it would do.
 */

use WHMCS\Database\Capsule;
use WHMCS\Module\Server\Xpanel\Client;
use WHMCS\Module\Server\Xpanel\ClientError;

if (PHP_SAPI !== 'cli') {
    http_response_code(404);
    exit;
}

const USAGE = <<<'TEXT'
Look only:   php move-services.php --from=OLD_SERVER --to=XPANEL_SERVER --map=OLD_PRODUCT:NEW_PRODUCT[,...]
One service: add --service=ID[,ID]
Do it:       add --apply --record=FILE
Way back:    php move-services.php --undo=FILE [--service=ID] [--apply]

Every number is the id WHMCS shows in the address of that server, product or service.

TEXT;

/** Ends the run with a reason. */
function stop(string $why): void
{
    fwrite(STDERR, "STOP  $why\n");
    exit(2);
}

function ids(string $list): array
{
    return array_map('intval', array_filter(explode(',', $list), 'strlen'));
}

/** What must stay the same in a service that changes its product and server. */
function kept(object $service): array
{
    $keys = ['userid', 'domain', 'username', 'password', 'domainstatus', 'amount', 'billingcycle', 'nextduedate'];
    return array_intersect_key((array) $service, array_flip($keys));
}

function service(int $id): ?object
{
    return Capsule::table('tblhosting')->where('id', $id)->first();
}

/** Gives a service another product and server in one call, and reads back that nothing else changed. */
function place(int $id, int $product, int $server, array $fields = []): ?string
{
    $before = service($id);
    $change = ['serviceid' => $id, 'pid' => $product, 'serverid' => $server];
    if ($fields) {
        $change['customfields'] = base64_encode(serialize($fields));
    }
    $answer = localAPI('UpdateClientProduct', $change);
    $after = service($id);
    if (($answer['result'] ?? '') !== 'success') {
        return 'WHMCS refused: ' . ($answer['message'] ?? 'no reason');
    }
    if ((int) $after->packageid !== $product || (int) $after->server !== $server) {
        return 'WHMCS answered success, but the product or the server is not the one asked for';
    }
    $changed = array_keys(array_diff_assoc(kept($after), kept($before)));
    return $changed ? 'WHMCS also changed ' . implode(', ', $changed) : null;
}

/** The values of a service's custom fields by the field of the same name in the new product. */
function fields(int $service, int $old, int $new, array &$held): array
{
    $named = fn (int $product) => Capsule::table('tblcustomfields')
        ->where('type', 'product')->where('relid', $product)->pluck('fieldname', 'id');
    $target = [];
    foreach ($named($new) as $id => $name) {
        $target[$name] = $id;
    }
    $values = [];
    foreach ($named($old) as $id => $name) {
        $value = Capsule::table('tblcustomfieldsvalues')->where('fieldid', $id)->where('relid', $service)->value('value');
        if ((string) $value === '') {
            continue;
        }
        if (isset($target[$name])) {
            $values[$target[$name]] = $value;
        } else {
            $held[] = "the new product has no custom field \"$name\"";
        }
    }
    return $values;
}

/** Whether the options the service was sold with exist in the new product. */
function optionsFit(int $service, int $product): bool
{
    $chosen = Capsule::table('tblhostingconfigoptions')->where('relid', $service)->pluck('configid');
    foreach ($chosen as $option) {
        $group = Capsule::table('tblproductconfigoptions')->where('id', $option)->value('gid');
        $linked = Capsule::table('tblproductconfiglinks')->where('gid', $group)->where('pid', $product)->first();
        if (!$linked) {
            return false;
        }
    }
    return true;
}

$root = dirname(__DIR__, 3);
is_file("$root/init.php") || stop("$root is not the folder of WHMCS");
require_once "$root/init.php";
require_once __DIR__ . '/lib/Client.php';

$asked = getopt('', ['from:', 'to:', 'map:', 'service:', 'record:', 'undo:', 'apply', 'help']);
$apply = isset($asked['apply']);
$only = ids($asked['service'] ?? '');

if (isset($asked['undo'])) {
    $lines = @file($asked['undo'], FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES);
    $lines !== false || stop("{$asked['undo']} cannot be read");
    $moves = [];
    foreach ($lines as $line) {
        $move = json_decode($line, true);
        is_array($move) || stop("{$asked['undo']} is not a record of this command");
        $moves[$move['service']] = $move;
    }
    $failed = 0;
    foreach ($moves as $id => $move) {
        if ($only && !in_array($id, $only, true)) {
            continue;
        }
        $service = service($id);
        if (!$service || (int) $service->packageid !== $move['newProduct'] || (int) $service->server !== $move['newServer']) {
            echo "SKIP  service $id is not where this record put it\n";
            continue;
        }
        $why = $apply ? place($id, $move['oldProduct'], $move['oldServer']) : null;
        echo $why === null ? ($apply ? 'BACK  ' : 'WOULD ') : 'FAIL  ';
        echo "service $id to product {$move['oldProduct']} on server {$move['oldServer']}" . ($why ? ": $why" : '') . "\n";
        if ($why !== null) {
            $failed = 1;
            break;
        }
    }
    exit($failed);
}

if (isset($asked['help']) || !isset($asked['from'], $asked['to'], $asked['map'])) {
    echo USAGE;
    exit(isset($asked['help']) ? 0 : 2);
}
$from = (int) $asked['from'];
$to = Capsule::table('tblservers')->where('id', (int) $asked['to'])->first();
$to || stop("there is no server {$asked['to']}");
$to->type === 'xpanel' || stop("server {$to->id} does not use the xPanel module");
$map = [];
foreach (explode(',', $asked['map']) as $pair) {
    [$old, $new] = array_map('intval', explode(':', $pair) + [1 => 0]);
    $product = Capsule::table('tblproducts')->where('id', $new)->first();
    $product && $product->servertype === 'xpanel' || stop("product $new does not use the xPanel module");
    $map[$old] = $product;
}
if ($apply) {
    isset($asked['record']) || stop('--apply needs --record=FILE: the way back is written there');
    $record = @fopen($asked['record'], 'a');
    $record || stop("{$asked['record']} cannot be written");
}

try {
    $listed = (new Client(
        (string) $to->hostname,
        (int) $to->port,
        trim((string) $to->accesshash) !== '' ? trim((string) $to->accesshash) : (string) decrypt($to->password)
    ))->call('ListAccounts')['accounts'];
} catch (ClientError $e) {
    stop($e->getMessage());
}
$accounts = array_column($listed, null, 'username');

$services = Capsule::table('tblhosting')->where('server', $from)->whereIn('domainstatus', ['Active', 'Suspended'])->get();
$names = [];
foreach ($services as $service) {
    $names[$service->username] = ($names[$service->username] ?? 0) + 1;
}
$count = ['ready' => 0, 'held' => 0];
foreach ($services as $service) {
    $id = (int) $service->id;
    if ($only && !in_array($id, $only, true)) {
        continue;
    }
    $old = (int) $service->packageid;
    $new = $map[$old] ?? null;
    $account = $accounts[$service->username] ?? null;
    $held = [];
    $values = [];
    if (!$new) {
        $held[] = "--map names no new product for product $old";
    } else {
        $values = fields($id, $old, (int) $new->id, $held);
        optionsFit($id, (int) $new->id) || $held[] = 'the new product lacks a configurable option of this service';
    }
    if ($names[$service->username] > 1) {
        $held[] = 'another service has the same username';
    }
    if (!$account) {
        $held[] = 'its account is not on the xPanel server';
    } else {
        if (strtolower($account['domain']) !== strtolower($service->domain)) {
            $held[] = "its domain there is {$account['domain']}";
        }
        if (($account['status'] === 'active') !== ($service->domainstatus === 'Active')) {
            $held[] = "its account is {$account['status']} there and {$service->domainstatus} here";
        }
    }
    $what = "service $id ({$service->username}, {$service->domain})";
    if ($held) {
        $count['held']++;
        echo "HELD  $what: " . implode('; ', $held) . "\n";
        continue;
    }
    if ($apply) {
        fwrite($record, json_encode([
            'service' => $id,
            'oldProduct' => $old,
            'oldServer' => $from,
            'newProduct' => (int) $new->id,
            'newServer' => (int) $to->id,
            'at' => gmdate('c'),
        ]) . "\n") && fflush($record) || stop('the record cannot be written');
        $why = place($id, (int) $new->id, (int) $to->id, $values);
        if ($why !== null) {
            stop("$what: $why. Take it back with --undo={$asked['record']} --service=$id --apply");
        }
    }
    $count['ready']++;
    echo ($apply ? 'MOVED ' : 'READY ') . "$what: product $old to {$new->id}\n";
    if ($account['package'] !== $new->configoption1) {
        echo "      its plan there is {$account['package']}, the product names {$new->configoption1}: Change Package sets it\n";
    }
}
echo $apply ? "{$count['ready']} moved" : "{$count['ready']} ready, nothing changed", ", {$count['held']} held\n";
exit($count['held'] ? 1 : 0);
