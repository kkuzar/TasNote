(function_definition name: (identifier) @name) @definition.function
(class_definition name: (identifier) @name) @definition.class
(module (expression_statement (assignment left: (identifier) @name) @definition.constant)
  (#match? @name "^_*[A-Z][A-Z0-9_]*$"))

(call function: [
  (identifier) @reference.call
  (attribute attribute: (identifier) @reference.call)
])
(decorator [
  (identifier) @reference.call
  (attribute attribute: (identifier) @reference.call)
])

(import_statement name: [
  (dotted_name (identifier) @reference.import .)
  (aliased_import name: (dotted_name (identifier) @reference.import .))
])
(import_from_statement name: [
  (dotted_name (identifier) @reference.import .)
  (aliased_import name: (dotted_name (identifier) @reference.import .))
])

(class_definition superclasses: (argument_list [
  (identifier) @reference.type
  (attribute attribute: (identifier) @reference.type)
]))
(type (identifier) @reference.type)
(type (generic_type (identifier) @reference.type))
