<?php
// OpenCart's own command line installer, then what its administration asks for after an installation:
// no `install` folder, the storage outside the served folder, another name for the `admin` folder.
rename('config-dist.php', 'config.php') || xpanel_stop('config.php could not be written');
rename('admin/config-dist.php', 'admin/config.php') || xpanel_stop('admin/config.php could not be written');

// Its installer takes passwords of 5 to 20 characters only, so the chosen one is stored after it.
$_SERVER['argv'] = [
    'cli_install.php', 'install',
    '--username', $app['adminName'],
    '--email', $app['adminEmail'],
    '--password', bin2hex(random_bytes(10)),
    '--http_server', $app['url'] . '/',
    '--db_hostname', $app['database']['host'],
    '--db_username', $app['database']['user'],
    '--db_password', $app['database']['password'],
    '--db_database', $app['database']['name'],
];
ob_start();
require $app['folder'] . '/install/cli_install.php';
$said = trim(ob_get_clean());
restore_error_handler();
// The installer ends with 0 whatever happened; only these words say that it worked.
str_starts_with($said, 'SUCCESS!') || xpanel_stop("OpenCart was not installed. $said");

$db = new mysqli($app['database']['host'], $app['database']['user'], $app['database']['password'], $app['database']['name']);
$db->set_charset('utf8mb4');
$db->execute_query('UPDATE oc_user SET password = ? WHERE user_id = 1', [password_hash($app['adminPassword'], PASSWORD_DEFAULT)]);
$title = htmlspecialchars($app['title'], ENT_COMPAT, 'UTF-8');
$settings = [
    'config_name' => $title,
    'config_owner' => $title,
    'config_description' => json_encode(['1' => ['meta_title' => $title, 'meta_description' => '', 'meta_keyword' => '']]),
    'config_error_display' => '0',
];
foreach ($settings as $name => $value) {
    $db->execute_query('UPDATE oc_setting SET `value` = ? WHERE store_id = 0 AND `key` = ?', [$value, $name]);
}

xpanel_remove('install');
xpanel_move('system/storage', $app['data'] . '/storage');
xpanel_move('admin', 'manage');
$settle = function (string $file, array $lines): void {
    $text = file_get_contents($file);
    foreach ($lines as $name => $value) {
        $text = preg_replace_callback("/^define\\('$name', .*\$/m", fn () => "define('$name', $value);", $text, 1, $found);
        $found === 1 || xpanel_stop("$file has no $name");
    }
    file_put_contents($file, $text) !== false || xpanel_stop("$file could not be written");
    chmod($file, 0640);
};
$storage = ['DIR_STORAGE' => var_export($app['data'] . '/storage/', true)];
$settle('config.php', $storage);
$settle('manage/config.php', $storage + [
    'HTTP_SERVER' => var_export($app['url'] . '/manage/', true),
    'DIR_APPLICATION' => "DIR_OPENCART . 'manage/'",
]);

// `cron.php` of OpenCart 4.1 cannot run: it never loads the libraries it needs. The address its
// administration gives for the same job, `index.php?route=cron/cron`, works from the command line too.
file_put_contents('run-cron.php', <<<'PHP'
<?php
PHP_SAPI === 'cli' || exit;
chdir(__DIR__);
$_GET = ['route' => 'cron/cron'];
$_SERVER = ['REMOTE_ADDR' => '127.0.0.1', 'REQUEST_METHOD' => 'GET', 'HTTP_USER_AGENT' => 'cron'] + $_SERVER;
require 'index.php';

PHP) !== false || xpanel_stop('run-cron.php could not be written');
