<?php

/** Calls one function of the unpacked module as WHMCS does: `php call.php FOLDER FUNCTION PARAMETERS`, all in JSON. */

require __DIR__ . '/init.php';

[, $folder, $function, $params] = $argv;
require "$folder/modules/servers/xpanel/xpanel.php";
try {
    echo json_encode(['answer' => ("xpanel_$function")(json_decode($params, true))]);
} catch (\Exception $e) {
    echo json_encode(['thrown' => $e->getMessage()]);
}
