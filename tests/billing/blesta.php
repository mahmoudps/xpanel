<?php

/**
 * A stand-in for Blesta: what a module uses of it, as its documentation gives it. `php blesta.php
 * FOLDER CALLS` runs `[[method, argument, …], …]` on one module and prints what each answered, the
 * errors it set, the log and what it asked Blesta to change.
 */

const DS = DIRECTORY_SEPARATOR;
define('ROOT', $argv[1] . DS);

class Configure
{
    public static string $language = 'en_us';

    public static function get(string $name)
    {
        return $name === 'Blesta.language' ? self::$language : throw new Exception($name);
    }
}

class Language
{
    private static array $lang = [];

    public static function loadLang(string $file, ?string $language, string $folder): void
    {
        $lang = [];
        include $folder . ($language ?? Configure::$language) . DS . "$file.php";
        self::$lang += $lang;
    }

    public static function _(string $key, bool $return = false)
    {
        $text = self::$lang[$key] ?? throw new Exception("no text $key");
        if ($return) {
            return $text;
        }
        echo $text;
    }
}

class Input
{
    public array|false $errors = false;

    public function setErrors(array $errors): void
    {
        $this->errors = $errors;
    }
}

class Clients
{
    public function get($id): object
    {
        return (object) ['id' => $id, 'email' => 'owner@shopco.example.com'];
    }
}

/** Who is signed in; the task that carries out waiting orders has nobody. */
class Session
{
    public static array $held = [];

    public function read(string $name)
    {
        return self::$held[$name] ?? '';
    }
}

class Services
{
    public static array $edited = [];

    public function editField($service_id, array $vars): void
    {
        self::$edited[] = [$service_id, $vars];
    }
}

/** The helpers of a view write their names and values, so a test reads what a page holds. */
class Helper
{
    public function __call(string $name, array $given)
    {
        if ($name === 'safe') {
            return htmlspecialchars((string) $given[0]);
        }
        echo "<$name " . htmlspecialchars(json_encode($given, JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE), ENT_NOQUOTES) . '>';
    }
}

class Loader
{
    public static function loadComponents(object $to, array $names): void
    {
        foreach ($names as $name) {
            $to->$name = new $name();
        }
    }

    public static function loadModels(object $to, array $names): void
    {
        self::loadComponents($to, $names);
    }

    public static function loadHelpers(object $to, array $names): void
    {
        foreach ($names as $name) {
            $to->$name = new Helper();
        }
    }
}

#[AllowDynamicProperties]
class View
{
    public string $base_uri = '/';
    private string $folder;
    private array $values = [];

    public function __construct(private string $file, private string $view)
    {
    }

    public function setDefaultView(string $folder): void
    {
        $this->folder = $folder;
    }

    public function set(string $name, $value): void
    {
        $this->values[$name] = $value;
    }

    public function _(string $key, bool $return = false)
    {
        return Language::_($key, $return);
    }

    public function fetch(): string
    {
        extract($this->values);
        ob_start();
        include ROOT . $this->folder . 'views' . DS . $this->view . DS . $this->file . '.pdt';
        return ob_get_clean();
    }
}

class ModuleFields
{
    public array $fields = [];

    public function label(string $text, string $for): object
    {
        return new class ($text, $for) {
            public array $inside = [];

            public function __construct(public string $text, public string $for)
            {
            }

            public function attach(array $field): void
            {
                $this->inside[] = $field;
            }
        };
    }

    public function __call(string $kind, array $given): array
    {
        return [$kind, ...$given];
    }

    public function setField(object $label): void
    {
        $this->fields[] = $label;
    }
}

#[AllowDynamicProperties]
abstract class Module
{
    public string $base_uri = '/admin/';
    public array $rows = [];
    public array $logged = [];
    public array $messages = [];

    protected function loadConfig(string $path): void
    {
        json_decode(file_get_contents($path), true, 9, JSON_THROW_ON_ERROR);
    }

    protected function getModuleRow($id = null): ?object
    {
        return $this->rows[0] ?? null;
    }

    protected function getModuleRows($group = null): array
    {
        return $this->rows;
    }

    protected function serviceFieldsToObject(array $fields): object
    {
        return (object) array_column($fields, 'value', 'key');
    }

    protected function log($url, $data = null, $direction = 'input', $success = false): void
    {
        $this->logged[] = [$url, $data, $direction, $success];
    }

    protected function setMessage($type, $message): void
    {
        $this->messages[] = [$type, $message];
    }
}

$given = json_decode($argv[2], true);
Configure::$language = $given['language'] ?? 'en_us';
Session::$held = $given['session'] ?? [];
require ROOT . 'components/modules/xpanel/xpanel.php';

$module = new Xpanel();
if (isset($given['server'])) {
    $module->rows = [(object) ['id' => 4, 'meta' => (object) $given['server']]];
}
$answers = [];
// Blesta hands its records over as objects and what a form sent as an array.
$record = fn ($value) => is_array($value) && isset($value['id']) ? json_decode(json_encode($value)) : $value;
foreach ($given['calls'] as $call) {
    $method = array_shift($call);
    $call = array_map($record, $call);
    $module->Input->errors = false;
    $answer = $module->$method(...$call);
    $answers[] = $module->Input->errors ? ['errors' => $module->Input->errors] : $answer;
}
echo json_encode([
    'answers' => $answers, 'log' => $module->logged, 'messages' => $module->messages, 'edited' => Services::$edited,
]);
