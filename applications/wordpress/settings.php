<?php
$text = file_get_contents('wp-config-sample.php');
$quoted = fn (string $value): string => "'" . addcslashes($value, "\\'") . "'";
$values = [
    'DB_NAME' => $app['database']['name'],
    'DB_USER' => $app['database']['user'],
    'DB_PASSWORD' => $app['database']['password'],
    'DB_HOST' => $app['database']['host'],
    'DB_CHARSET' => 'utf8mb4',
];
foreach (['AUTH_KEY', 'SECURE_AUTH_KEY', 'LOGGED_IN_KEY', 'NONCE_KEY', 'AUTH_SALT', 'SECURE_AUTH_SALT', 'LOGGED_IN_SALT', 'NONCE_SALT'] as $name) {
    $values[$name] = bin2hex(random_bytes(32));
}
foreach ($values as $name => $value) {
    $text = preg_replace_callback(
        "/^define\\(\\s*'$name',.*\$/m",
        fn () => "define( '$name', {$quoted($value)} );",
        $text,
        1,
        $found,
    );
    $found === 1 || xpanel_stop("wp-config-sample.php has no $name");
}
file_put_contents('wp-config.php', $text) !== false || xpanel_stop('wp-config.php could not be written');
chmod('wp-config.php', 0640);
