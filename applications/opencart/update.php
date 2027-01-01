<?php
// The upgrade of `install/`, step after step, as its page in the browser asks for them.
$admin = null;
foreach (glob('*/config.php') as $file) {
    if (preg_match("/^define\\('APPLICATION', 'Admin'\\);/m", file_get_contents($file))) {
        $admin = dirname($file);
    }
}
$address = parse_url($app['url']);
$_SERVER = [
    'HTTP_HOST' => $address['host'],
    'SERVER_PORT' => $address['scheme'] === 'https' ? 443 : 80,
    'HTTPS' => $address['scheme'] === 'https' ? 'on' : '',
    'SCRIPT_NAME' => $app['path'] . '/install/index.php',
    'REQUEST_URI' => $app['path'] . '/install/index.php',
    'REQUEST_METHOD' => 'GET',
    'REMOTE_ADDR' => '127.0.0.1',
    'DOCUMENT_ROOT' => $app['folder'],
] + $_SERVER;
$_GET = ['route' => 'upgrade/upgrade_1', 'admin' => $admin];

ob_start();
try {
    require $app['folder'] . '/install/index.php';
    for ($left = 200; ; $left--) {
        $said = ob_get_clean();
        $step = json_decode($said, true);
        // The page stops at a step that answers anything but its data, so a warning of PHP ends it too.
        is_array($step) || xpanel_stop('the upgrade of OpenCart stopped: ' . strip_tags($said));
        isset($step['error']) && xpanel_stop('the upgrade of OpenCart stopped: ' . strip_tags($step['error']));
        if (!isset($step['next'])) {
            break;
        }
        $left > 0 || xpanel_stop('the upgrade of OpenCart does not come to an end');
        parse_str(parse_url(html_entity_decode($step['next']), PHP_URL_QUERY), $request->get);
        ob_start();
        $response->setOutput('');
        $registry->get('load')->controller($request->get['route']);
        echo $response->getOutput();
    }
} catch (\Throwable $e) {
    xpanel_stop('the upgrade of OpenCart stopped: ' . $e->getMessage());
}
isset($step['success']) || xpanel_stop('the upgrade of OpenCart did not finish');

// `install/` works with the storage the release brings; its files then go to where the storage was moved.
$storage = 'system/storage';
if (preg_match("/^define\\('DIR_STORAGE', '([^']+)'\\);/m", file_get_contents('config.php'), $found)) {
    $storage = rtrim($found[1], '/');
    xpanel_remove("$storage/vendor");
    xpanel_lay('system/storage', $storage, ['logs/error.log']);
    xpanel_remove('system/storage');
}
foreach (array_diff(scandir("$storage/cache"), ['.', '..', 'index.html']) as $name) {
    xpanel_remove("$storage/cache/$name");
}
xpanel_remove('install');
