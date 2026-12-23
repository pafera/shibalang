#include <stdio.h>
#include <stdlib.h>

typedef struct Node {
    struct Node *left;
    struct Node *right;
} Node;

static Node *make(long depth) {
    Node *node = malloc(sizeof(Node));
    if (depth == 0) {
        node->left = NULL;
        node->right = NULL;
        return node;
    }
    node->left = make(depth - 1);
    node->right = make(depth - 1);
    return node;
}

static long count(const Node *node) {
    long n = 1;
    if (node->left) n += count(node->left);
    if (node->right) n += count(node->right);
    return n;
}

static void free_tree(Node *node) {
    if (node->left) free_tree(node->left);
    if (node->right) free_tree(node->right);
    free(node);
}

int main(void) {
    long total = 0;
    for (long depth = 1; depth < 24; depth++) {
        Node *tree = make(depth);
        total += count(tree);
        free_tree(tree);
    }
    printf("nodes %ld\n", total);
    return 0;
}
