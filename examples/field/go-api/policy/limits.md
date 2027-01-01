Keep the old exported method for existing callers. Introduce a differently
named adapter when a new type is needed. For new methods keep at most two
parameters, counting grouped arguments separately. An existing baseline
can cover the original count. It cannot waive a signature change or removal.
