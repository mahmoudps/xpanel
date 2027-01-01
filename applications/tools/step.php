<?php
// Runs one step of an application's description, as the account, in the application's folder. The
// step and what the description may use come on standard input, so neither the process list nor a
// file shows a password. A step that runs a program of the application has this file in front of it
// (`auto_prepend_file`), so the program starts as from a command line; every other step is this file.

/** Everything of the application that a description names, `{adminName}` or `{database.name}`. */
function xpanel_words(array $app, string $under = ''): array
{
    $words = [];
    foreach ($app as $name => $value) {
        $words += is_array($value)
            ? xpanel_words($value, "$under$name.")
            : ["{{$under}{$name}}" => (string) $value];
    }
    return $words;
}

function xpanel_stop(string $reason): never
{
    fwrite(STDERR, "\n$reason\n");
    exit(1);
}

/** Removes `$path`, but not what `$spared` names below it nor the folders that lead there. */
function xpanel_remove(string $path, array $spared = []): void
{
    if (in_array($path, $spared, true)) {
        return;
    }
    if (is_dir($path) && !is_link($path)) {
        @chmod($path, 0700);
        foreach (array_diff(scandir($path) ?: [], ['.', '..']) as $name) {
            xpanel_remove("$path/$name", $spared);
        }
        $leads = array_filter($spared, fn ($one) => str_starts_with($one, "$path/") && xpanel_there($one));
        $leads !== [] || rmdir($path) || xpanel_stop("$path could not be removed");
    } elseif (xpanel_there($path)) {
        unlink($path) || xpanel_stop("$path could not be removed");
    }
}

function xpanel_there(string $path): bool
{
    return is_link($path) || file_exists($path);
}

function xpanel_move(string $from, string $to): void
{
    if (!is_dir(dirname($to))) {
        mkdir(dirname($to), 0755, true) || xpanel_stop(dirname($to) . ' could not be made');
    }
    rename($from, $to) || xpanel_stop("$to could not be written");
}

/** Puts the files of `$from` over those of `$to`; what only `$to` has stays, and `$spared` too. */
function xpanel_lay(string $from, string $to, array $spared): void
{
    foreach (array_diff(scandir($from), ['.', '..']) as $name) {
        if (in_array("$to/$name", $spared, true) && xpanel_there("$to/$name")) {
            continue;
        }
        if (is_dir("$from/$name") && !is_link("$from/$name") && is_dir("$to/$name")) {
            xpanel_lay("$from/$name", "$to/$name", $spared);
            continue;
        }
        if (is_dir("$to/$name") && !is_link("$to/$name")) {
            xpanel_remove("$to/$name", $spared);
        }
        xpanel_move("$from/$name", "$to/$name");
    }
}

/**
 * Replaces what the new release brings and removes `$gone`. What `$spared` names is never moved, not
 * even for a moment: a step that is cut off leaves it where it is.
 */
function xpanel_replace(string $from, string $to, array $spared, array $gone): void
{
    foreach ([...$gone, ...array_diff(scandir($from), ['.', '..'])] as $path) {
        xpanel_remove("$to/$path", $spared);
    }
    xpanel_lay($from, $to, $spared);
}

/** Moves the application out of its folder: everything in it except what belongs to others. */
function xpanel_gather(string $from, string $to, array $others): void
{
    foreach (array_diff(scandir($from) ?: [], ['.', '..']) as $name) {
        $inside = array_filter($others, fn ($other) => str_starts_with("$other/", "$name/"));
        if ($inside === []) {
            xpanel_move("$from/$name", "$to/$name");
        } elseif (!in_array($name, $inside, true)) {
            $below = array_map(fn ($other) => substr($other, strlen($name) + 1), $inside);
            xpanel_gather("$from/$name", "$to/$name", array_values($below));
        }
    }
}

umask(0022);
$in = json_decode(stream_get_contents(STDIN), true);
// The folder of a new application is made after its release was unpacked and arranged.
isset($in['step']['arrange']) || chdir($in['app']['folder'])
    || xpanel_stop('the folder of the application cannot be opened');
$step = $in['step'];
$app = $in['app'];
unset($in);
// What belongs to other sites and applications inside this folder is never touched.
$spared = fn (array $own): array => array_map(
    fn ($path) => "{$app['folder']}/$path",
    [...$own, ...$app['others'] ?? []],
);
if (isset($step['lay'])) {
    xpanel_lay($app['new'], $app['folder'], $spared($step['lay']['except'] ?? []));
    exit(0);
}
if (isset($step['replace'])) {
    $keep = $spared($step['replace']['keep'] ?? []);
    xpanel_replace($app['new'], $app['folder'], $keep, $step['replace']['gone'] ?? []);
    exit(0);
}
if (isset($step['arrange'])) {
    // What was unpacked, into the shape the description gives the release.
    foreach ($step['arrange'] as $part) {
        $to = rtrim($app['new'] . '/' . $part['to'], '/');
        is_dir($part['from']) || xpanel_stop('the archive does not hold the application');
        is_dir($to) || mkdir($to, 0755, true) || xpanel_stop("$to could not be made");
        xpanel_lay($part['from'], $to, []);
    }
    exit(0);
}
if (isset($step['gather'])) {
    xpanel_gather($app['folder'], $step['gather']['to'], $step['gather']['others']);
    exit(0);
}
if (isset($step['script'])) {
    $words = xpanel_words($app);
    $argv = [$argv[0]];
    foreach ($step['arguments'] ?? [] as $word) {
        $argv[] = strtr($word, $words);
    }
    $argc = count($argv);
    $_SERVER['argv'] = $argv;
    $_SERVER['argc'] = $argc;
    chdir($app['folder'] . '/' . ($step['from'] ?? ''));
    unset($step, $app, $words, $word, $spared);
} else {
    $code = $step['code'];
    unset($step, $spared);
    eval($code);
}
