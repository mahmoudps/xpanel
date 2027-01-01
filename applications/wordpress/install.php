<?php
$address = parse_url($app['url']);
$_SERVER['HTTP_HOST'] = $address['host'];
$_SERVER['REQUEST_URI'] = ($address['path'] ?? '') . '/wp-admin/install.php';
$_SERVER['REQUEST_METHOD'] = 'GET';
$_SERVER['SERVER_PROTOCOL'] = 'HTTP/1.1';
if ($address['scheme'] === 'https') {
    $_SERVER['HTTPS'] = 'on';
}
define('WP_INSTALLING', true);
define('WP_SITEURL', $app['url']);
require $app['folder'] . '/wp-load.php';
require_once ABSPATH . 'wp-admin/includes/upgrade.php';
// The panel tells the person itself; no mail leaves the server for an installation.
add_filter('pre_wp_mail', '__return_true');
$made = wp_install($app['title'], $app['adminName'], $app['adminEmail'], true, '', wp_slash($app['adminPassword']));
is_wp_error($made) && xpanel_stop($made->get_error_message());
