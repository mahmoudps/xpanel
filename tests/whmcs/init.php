<?php

/**
 * A stand-in for WHMCS: the few things the module uses of it, over tables in the JSON file named by
 * WHMCS_TABLES. Its log goes to the file named by WHMCS_LOG.
 */

namespace WHMCS\Service {
    class Status
    {
        const ACTIVE = 'Active';
        const SUSPENDED = 'Suspended';
    }
}

namespace WHMCS\Database {
    /** The query builder of WHMCS, as far as the module asks it. */
    class Capsule
    {
        private array $tests = [];

        private function __construct(private string $table)
        {
        }

        public static function all(): array
        {
            return json_decode(file_get_contents(getenv('WHMCS_TABLES')), true);
        }

        public static function table(string $table): self
        {
            isset(self::all()[$table]) || throw new \Exception("no table $table");
            return new self($table);
        }

        public static function raw(string $sql): string
        {
            return $sql === 'now()' ? '2026-12-29 20:15:00' : throw new \Exception($sql);
        }

        public function where(string $column, $value): self
        {
            return $this->whereIn($column, [$value]);
        }

        public function whereIn(string $column, array $values): self
        {
            $this->tests[] = fn (array $row) => in_array((string) $row[$column], array_map('strval', $values), true);
            return $this;
        }

        private function fits(array $row): bool
        {
            foreach ($this->tests as $test) {
                if (!$test($row)) {
                    return false;
                }
            }
            return true;
        }

        public function get(): array
        {
            $rows = array_filter(self::all()[$this->table], fn ($row) => $this->fits($row));
            return array_map(fn ($row) => (object) $row, array_values($rows));
        }

        public function first(): ?object
        {
            return $this->get()[0] ?? null;
        }

        public function value(string $column)
        {
            return $this->first()->$column ?? null;
        }

        public function pluck(string $column, ?string $key = null): array
        {
            return array_column($this->get(), $column, $key);
        }

        public function update(array $change): int
        {
            $all = self::all();
            $count = 0;
            foreach ($all[$this->table] as &$row) {
                if ($this->fits($row)) {
                    $row = $change + $row;
                    $count++;
                }
            }
            file_put_contents(getenv('WHMCS_TABLES'), json_encode($all));
            return $count;
        }
    }
}

namespace {
    define('WHMCS', true);

    class Lang
    {
        public static function getName(): string
        {
            return getenv('WHMCS_LANGUAGE') ?: 'english';
        }
    }

    function logModuleCall($module, $action, $request, $response, $processed, $secrets)
    {
        file_put_contents(getenv('WHMCS_LOG'), json_encode([$action, $request, $response, $secrets]) . "\n", FILE_APPEND);
    }

    function decrypt($value)
    {
        return base64_decode($value);
    }

    /** Only the call the tool makes, with a fault when the test asks for one. */
    function localAPI(string $command, array $values): array
    {
        $command === 'UpdateClientProduct' || throw new \Exception($command);
        $change = ['packageid' => $values['pid'], 'server' => $values['serverid']];
        if (getenv('WHMCS_FAULT') === 'refused') {
            return ['result' => 'error', 'message' => 'Service ID Not Found'];
        }
        if (getenv('WHMCS_FAULT') === 'price') {
            $change['amount'] = '0.00';
        }
        $service = \WHMCS\Database\Capsule::table('tblhosting')->where('id', $values['serviceid']);
        $service->update($change);
        if (isset($values['customfields'])) {
            $all = \WHMCS\Database\Capsule::all();
            foreach (unserialize(base64_decode($values['customfields'])) as $field => $value) {
                $all['tblcustomfieldsvalues'][] = ['fieldid' => $field, 'relid' => $values['serviceid'], 'value' => $value];
            }
            file_put_contents(getenv('WHMCS_TABLES'), json_encode($all));
        }
        return ['result' => 'success'];
    }
}
