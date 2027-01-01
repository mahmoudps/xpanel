<?php
define('WP_INSTALLING', true);
$_SERVER['HTTP_HOST'] = parse_url($app['url'], PHP_URL_HOST);
$_SERVER['REQUEST_METHOD'] = 'GET';
require $app['folder'] . '/wp-load.php';
require_once ABSPATH . 'wp-admin/includes/upgrade.php';
wp_upgrade();
