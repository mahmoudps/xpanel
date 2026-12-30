<?php

/** Calls one function of the module as WHMCS does: `php call.php FUNCTION PARAMETERS`, both answers in JSON. */

require __DIR__ . '/init.php';
require dirname(__DIR__, 2) . '/modules/servers/xpanel/xpanel.php';

[, $function, $params] = $argv;
try {
    echo json_encode(['answer' => ("xpanel_$function")(json_decode($params, true))]);
} catch (\Exception $e) {
    echo json_encode(['thrown' => $e->getMessage()]);
}
