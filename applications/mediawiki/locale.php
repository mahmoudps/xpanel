<?php
// MediaWiki tells the programs it starts which language they speak with putenv(). A panel may refuse both, and
// without the function no page opens; where it is missing, nothing is there to be told.
$settings = 'LocalSettings.php';
$own = "\nif (!function_exists('putenv')) {\n    function putenv(string \$assignment): bool\n    {\n        return true;\n    }\n}\n";
file_put_contents($settings, $own, FILE_APPEND) || xpanel_stop("$settings could not be written.");
