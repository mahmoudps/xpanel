<?php
// The addresses this site answers on, and its private folders, outside what visitors reach.
$quoted = fn (string $value): string => var_export($value, true);
$settings = 'sites/default/settings.php';
$written = file_put_contents($settings, file_get_contents('sites/default/default.settings.php') . implode("\n", [
    '',
    '$settings[\'trusted_host_patterns\'] = [' . $quoted('^(www\.)?' . preg_quote($app['domain']) . '$') . '];',
    '$settings[\'config_sync_directory\'] = ' . $quoted($app['data'] . '/config') . ';',
    '$settings[\'file_private_path\'] = ' . $quoted($app['data'] . '/private') . ';',
    '',
]));
$written || xpanel_stop("$settings could not be written.");
foreach (['config', 'private'] as $name) {
    mkdir($app['data'] . "/$name", 0700) || xpanel_stop('The data folder could not be written.');
}

$_SERVER['HTTP_HOST'] = parse_url($app['url'], PHP_URL_HOST);
$_SERVER['REQUEST_URI'] = $app['path'] . '/core/install.php';
$_SERVER['SCRIPT_NAME'] = $app['path'] . '/core/install.php';
$_SERVER['REQUEST_METHOD'] = 'GET';
$_SERVER['REMOTE_ADDR'] = '127.0.0.1';
if (str_starts_with($app['url'], 'https:')) {
    $_SERVER['HTTPS'] = 'on';
}
$loader = require 'autoload.php';
require_once 'core/includes/install.core.inc';
$driver = 'Drupal\mysql\Driver\Database\mysql';
try {
    install_drupal($loader, [
        'interactive' => false,
        'site_path' => 'sites/default',
        'parameters' => ['profile' => 'standard', 'langcode' => 'en'],
        'forms' => [
            'install_settings_form' => [
                'driver' => $driver,
                $driver => [
                    'database' => $app['database']['name'],
                    'username' => $app['database']['user'],
                    'password' => $app['database']['password'],
                    'host' => $app['database']['host'],
                ],
            ],
            'install_configure_form' => [
                'site_name' => $app['title'],
                'site_mail' => $app['adminEmail'],
                'account' => [
                    'name' => $app['adminName'],
                    'mail' => $app['adminEmail'],
                    'pass' => ['pass1' => $app['adminPassword'], 'pass2' => $app['adminPassword']],
                ],
                'enable_update_status_module' => true,
                'enable_update_status_emails' => true,
            ],
        ],
    ]);
} catch (Throwable $error) {
    xpanel_stop('Drupal could not be installed: ' . strip_tags($error->getMessage()));
}
// Drupal takes the right to write from it; only its own programs need to read it.
chmod($settings, 0440) || xpanel_stop("$settings could not be closed.");
