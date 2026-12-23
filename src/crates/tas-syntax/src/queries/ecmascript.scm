; Shared by JavaScript, TypeScript and TSX. Earlier patterns win for the same name.
(function_declaration name: (identifier) @name) @definition.function
(generator_function_declaration name: (identifier) @name) @definition.function
(class_declaration name: (_) @name) @definition.class
(class_body (method_definition name: (_) @name) @definition.method)
(variable_declarator
  name: (identifier) @name
  value: [(arrow_function) (function_expression) (generator_function)]) @definition.function
(program (lexical_declaration "const"
  (variable_declarator name: (identifier) @name) @definition.constant))
(program (export_statement (lexical_declaration "const"
  (variable_declarator name: (identifier) @name) @definition.constant)))

(call_expression function: [
  (identifier) @reference.call
  (member_expression property: (property_identifier) @reference.call)
])
(new_expression constructor: [
  (identifier) @reference.call
  (member_expression property: (property_identifier) @reference.call)
])

(import_clause (identifier) @reference.import)
(import_specifier name: (identifier) @reference.import)
(namespace_import (identifier) @reference.import)
