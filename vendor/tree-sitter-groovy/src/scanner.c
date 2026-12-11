// Groovy permits an omitted final statement separator before a closing brace
// or EOF. This token never consumes code and never separates adjacent statements.
#include "tree_sitter/parser.h"

enum TokenType { IMPLICIT_TERMINATOR };

void *tree_sitter_groovy_external_scanner_create(void) { return NULL; }
void tree_sitter_groovy_external_scanner_destroy(void *payload) { (void)payload; }
unsigned tree_sitter_groovy_external_scanner_serialize(void *payload, char *buffer) {
  (void)payload;
  (void)buffer;
  return 0;
}
void tree_sitter_groovy_external_scanner_deserialize(void *payload, const char *buffer, unsigned length) {
  (void)payload;
  (void)buffer;
  (void)length;
}
bool tree_sitter_groovy_external_scanner_scan(void *payload, TSLexer *lexer, const bool *valid_symbols) {
  (void)payload;
  if (!valid_symbols[IMPLICIT_TERMINATOR]) return false;
  while (lexer->lookahead == ' ' || lexer->lookahead == '\t' ||
         lexer->lookahead == '\r' || lexer->lookahead == '\n' ||
         lexer->lookahead == '\f') {
    lexer->advance(lexer, true);
  }
  if (lexer->lookahead != '}' && !lexer->eof(lexer)) return false;
  lexer->mark_end(lexer);
  lexer->result_symbol = IMPLICIT_TERMINATOR;
  return true;
}
